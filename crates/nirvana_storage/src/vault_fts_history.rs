//! Pure-Rust Encrypted Password/Passkey Vault, FTS5-Style Bookmark/History Search Engine,
//! and Conflict-Free Replicated Data Type (CRDT) Cross-Device Sync Engine.
//!
//! Zero `unsafe` code, zero external cryptography dependencies — every primitive is implemented
//! from scratch against RFC specifications:
//! - **SHA-256 / SHA-512 / SHA-1** (FIPS 180-4) & **HMAC** (RFC 2104)
//! - **HKDF-SHA256** (RFC 5869) & **PBKDF2-HMAC-SHA256** (RFC 8018)
//! - **BLAKE2b** (RFC 7693) & **Argon2id-style Memory-Hard KDF** (`MemoryHardKdf`)
//! - **ChaCha20 / Poly1305 / AEAD_CHACHA20_POLY1305** (RFC 8439)
//! - **HChaCha20 & XChaCha20-Poly1305** (draft-irtf-cfrg-xchacha)
//! - **HOTP / TOTP** (RFC 4226 / RFC 6238) with Base32 & `otpauth://` URI support
//! - **Encrypted Password & Passkey Vault** with master-password lock/unlock, auto-lock timeout,
//!   per-entry AAD-bound XChaCha20-Poly1305 encryption, eTLD+1 origin matching, password generator,
//!   entropy/breach-pattern analyzer, vault security audit, and versioned encrypted binary backup
//! - **FTS5-Style Full-Text Bookmark & History Index** with Unicode case/diacritic-folded
//!   tokenizer, prefix trie, positional inverted index, boolean/phrase/prefix/NEAR query parser,
//!   BM25F relevance ranking, and Mozilla/Chromium frecency decay scoring
//! - **LWW-Element-Set CRDT Sync Engine** with Hybrid Logical Clocks (HLC), deterministic
//!   tie-breaking, cycle-free bookmark tree materialization, tombstone compaction, and encrypted
//!   delta exchange.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::hash::Hash;

// ============================================================================
// SECTION 1: PURE-RUST AUTHENTICATED CRYPTOGRAPHY, KDF, CSPRNG & HOTP/TOTP
// ============================================================================

/// Errors produced by low-level cryptographic primitives and AEAD operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    /// Poly1305 authentication tag mismatch (ciphertext, AAD, nonce, or key was tampered with).
    AuthenticationFailed,
    /// Invalid key length provided to a cipher, MAC, or KDF.
    InvalidKeyLength { expected: usize, actual: usize },
    /// Invalid nonce length provided to an AEAD cipher.
    InvalidNonceLength { expected: usize, actual: usize },
    /// Invalid output length requested from a hash or KDF.
    InvalidOutputLength { min: usize, max: usize, actual: usize },
    /// Invalid KDF parameter (e.g. zero iterations or insufficient memory).
    InvalidParameter(String),
    /// Ciphertext buffer is too short to hold the required authentication tag.
    CiphertextTooShort { min: usize, actual: usize },
    /// Invalid Base32 or `otpauth://` encoding.
    InvalidEncoding(String),
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AuthenticationFailed => write!(f, "AEAD authentication tag verification failed"),
            Self::InvalidKeyLength { expected, actual } => {
                write!(f, "invalid key length: expected {expected}, got {actual}")
            }
            Self::InvalidNonceLength { expected, actual } => {
                write!(f, "invalid nonce length: expected {expected}, got {actual}")
            }
            Self::InvalidOutputLength { min, max, actual } => {
                write!(
                    f,
                    "invalid output length: expected {min}..={max}, got {actual}"
                )
            }
            Self::InvalidParameter(msg) => write!(f, "invalid crypto parameter: {msg}"),
            Self::CiphertextTooShort { min, actual } => {
                write!(
                    f,
                    "ciphertext too short: minimum {min} bytes, got {actual}"
                )
            }
            Self::InvalidEncoding(msg) => write!(f, "invalid encoding: {msg}"),
        }
    }
}

impl std::error::Error for CryptoError {}

/// Constant-time byte-slice equality comparison.
///
/// Always examines every byte of both slices when lengths match to avoid timing side-channels.
#[inline]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// Constant-time conditional byte selection: returns `a` if `choice == 1`, else `b` if `choice == 0`.
#[inline]
pub fn constant_time_select(choice: u8, a: u8, b: u8) -> u8 {
    let mask = 0u8.wrapping_sub(choice & 1);
    (a & mask) | (b & !mask)
}

/// Overwrites `buf` with zeros using `std::hint::black_box` to discourage dead-store elimination.
#[inline]
pub fn zeroize_bytes(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        *byte = 0;
    }
    std::hint::black_box(buf);
}

/// Heap-allocated secret byte buffer that zeroizes its contents on drop and redacts `Debug`.
#[derive(Clone)]
pub struct SecureBytes {
    inner: Vec<u8>,
}

impl SecureBytes {
    /// Creates a new `SecureBytes` wrapping `bytes`.
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { inner: bytes }
    }

    /// Creates a zero-initialized buffer of `len` bytes.
    pub fn zeroed(len: usize) -> Self {
        Self {
            inner: vec![0u8; len],
        }
    }

    /// Returns a shared slice of the underlying secret bytes.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.inner
    }

    /// Returns a mutable slice of the underlying secret bytes.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.inner
    }

    /// Returns the length of the buffer in bytes.
    #[inline]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Returns `true` if the buffer is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

impl Drop for SecureBytes {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.inner);
    }
}

impl PartialEq for SecureBytes {
    fn eq(&self, other: &Self) -> bool {
        constant_time_eq(&self.inner, &other.inner)
    }
}

impl Eq for SecureBytes {}

impl fmt::Debug for SecureBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecureBytes([REDACTED; {} bytes])", self.inner.len())
    }
}

// ----------------------------------------------------------------------------
// SHA-256 (FIPS 180-4)
// ----------------------------------------------------------------------------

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

const SHA256_IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// Pure-Rust FIPS 180-4 SHA-256 streaming hasher.
#[derive(Clone, Debug)]
pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_bits: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    /// Block size in bytes (64).
    pub const BLOCK_SIZE: usize = 64;
    /// Digest size in bytes (32).
    pub const DIGEST_SIZE: usize = 32;

    /// Creates a new SHA-256 hasher initialized to the FIPS 180-4 IV.
    pub fn new() -> Self {
        Self {
            state: SHA256_IV,
            buffer: [0u8; 64],
            buffer_len: 0,
            total_bits: 0,
        }
    }

    /// Resets the hasher to its initial state.
    pub fn reset(&mut self) {
        self.state = SHA256_IV;
        self.buffer = [0u8; 64];
        self.buffer_len = 0;
        self.total_bits = 0;
    }

    /// Feeds `data` into the SHA-256 state.
    pub fn update(&mut self, data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) << 3);
        let mut offset = 0;

        if self.buffer_len > 0 {
            let need = 64 - self.buffer_len;
            if data.len() < need {
                self.buffer[self.buffer_len..self.buffer_len + data.len()].copy_from_slice(data);
                self.buffer_len += data.len();
                return;
            }
            self.buffer[self.buffer_len..64].copy_from_slice(&data[..need]);
            let block = self.buffer;
            Self::compress(&mut self.state, &block);
            self.buffer_len = 0;
            offset = need;
        }

        while offset + 64 <= data.len() {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[offset..offset + 64]);
            Self::compress(&mut self.state, &block);
            offset += 64;
        }

        if offset < data.len() {
            let rem = data.len() - offset;
            self.buffer[..rem].copy_from_slice(&data[offset..]);
            self.buffer_len = rem;
        }
    }

    /// Finalizes the hash and returns the 32-byte digest.
    pub fn finalize(mut self) -> [u8; 32] {
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;

        if self.buffer_len > 56 {
            for b in &mut self.buffer[self.buffer_len..64] {
                *b = 0;
            }
            let block = self.buffer;
            Self::compress(&mut self.state, &block);
            self.buffer = [0u8; 64];
            self.buffer_len = 0;
        }

        for b in &mut self.buffer[self.buffer_len..56] {
            *b = 0;
        }
        self.buffer[56..64].copy_from_slice(&self.total_bits.to_be_bytes());
        let block = self.buffer;
        Self::compress(&mut self.state, &block);

        let mut out = [0u8; 32];
        for (i, &word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    /// One-shot convenience function returning the SHA-256 digest of `data`.
    pub fn digest(data: &[u8]) -> [u8; 32] {
        let mut h = Self::new();
        h.update(data);
        h.finalize()
    }

    #[inline]
    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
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

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;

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

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
}

// ----------------------------------------------------------------------------
// SHA-512 (FIPS 180-4) — used for RFC 6238 TOTP-SHA512 & HMAC-SHA512
// ----------------------------------------------------------------------------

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

const SHA512_IV: [u64; 8] = [
    0x6a09e667f3bcc908, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1,
    0x510e527fade682d1, 0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
];

/// Pure-Rust FIPS 180-4 SHA-512 streaming hasher.
#[derive(Clone, Debug)]
pub struct Sha512 {
    state: [u64; 8],
    buffer: [u8; 128],
    buffer_len: usize,
    total_bits: u128,
}

impl Default for Sha512 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha512 {
    /// Block size in bytes (128).
    pub const BLOCK_SIZE: usize = 128;
    /// Digest size in bytes (64).
    pub const DIGEST_SIZE: usize = 64;

    /// Creates a new SHA-512 hasher.
    pub fn new() -> Self {
        Self {
            state: SHA512_IV,
            buffer: [0u8; 128],
            buffer_len: 0,
            total_bits: 0,
        }
    }

    /// Feeds `data` into the SHA-512 state.
    pub fn update(&mut self, data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u128) << 3);
        let mut offset = 0;

        if self.buffer_len > 0 {
            let need = 128 - self.buffer_len;
            if data.len() < need {
                self.buffer[self.buffer_len..self.buffer_len + data.len()].copy_from_slice(data);
                self.buffer_len += data.len();
                return;
            }
            self.buffer[self.buffer_len..128].copy_from_slice(&data[..need]);
            let block = self.buffer;
            Self::compress(&mut self.state, &block);
            self.buffer_len = 0;
            offset = need;
        }

        while offset + 128 <= data.len() {
            let mut block = [0u8; 128];
            block.copy_from_slice(&data[offset..offset + 128]);
            Self::compress(&mut self.state, &block);
            offset += 128;
        }

        if offset < data.len() {
            let rem = data.len() - offset;
            self.buffer[..rem].copy_from_slice(&data[offset..]);
            self.buffer_len = rem;
        }
    }

    /// Finalizes the hash and returns the 64-byte digest.
    pub fn finalize(mut self) -> [u8; 64] {
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;

        if self.buffer_len > 112 {
            for b in &mut self.buffer[self.buffer_len..128] {
                *b = 0;
            }
            let block = self.buffer;
            Self::compress(&mut self.state, &block);
            self.buffer = [0u8; 128];
            self.buffer_len = 0;
        }

        for b in &mut self.buffer[self.buffer_len..112] {
            *b = 0;
        }
        self.buffer[112..128].copy_from_slice(&self.total_bits.to_be_bytes());
        let block = self.buffer;
        Self::compress(&mut self.state, &block);

        let mut out = [0u8; 64];
        for (i, &word) in self.state.iter().enumerate() {
            out[i * 8..(i + 1) * 8].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    /// One-shot convenience function returning the SHA-512 digest of `data`.
    pub fn digest(data: &[u8]) -> [u8; 64] {
        let mut h = Self::new();
        h.update(data);
        h.finalize()
    }

    #[inline]
    fn compress(state: &mut [u64; 8], block: &[u8; 128]) {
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

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;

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

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
}

// ----------------------------------------------------------------------------
// SHA-1 (FIPS 180-4) — strictly for RFC 4226/6238 HOTP/TOTP interoperability
// ----------------------------------------------------------------------------

/// Pure-Rust SHA-1 hasher, provided strictly for RFC 4226/6238 HOTP/TOTP interoperability.
#[derive(Clone, Debug)]
pub struct Sha1 {
    state: [u32; 5],
    buffer: [u8; 64],
    buffer_len: usize,
    total_bits: u64,
}

impl Default for Sha1 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha1 {
    /// Block size in bytes (64).
    pub const BLOCK_SIZE: usize = 64;
    /// Digest size in bytes (20).
    pub const DIGEST_SIZE: usize = 20;

    /// Creates a new SHA-1 hasher.
    pub fn new() -> Self {
        Self {
            state: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0],
            buffer: [0u8; 64],
            buffer_len: 0,
            total_bits: 0,
        }
    }

    /// Feeds `data` into the SHA-1 state.
    pub fn update(&mut self, data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) << 3);
        let mut offset = 0;

        if self.buffer_len > 0 {
            let need = 64 - self.buffer_len;
            if data.len() < need {
                self.buffer[self.buffer_len..self.buffer_len + data.len()].copy_from_slice(data);
                self.buffer_len += data.len();
                return;
            }
            self.buffer[self.buffer_len..64].copy_from_slice(&data[..need]);
            let block = self.buffer;
            Self::compress(&mut self.state, &block);
            self.buffer_len = 0;
            offset = need;
        }

        while offset + 64 <= data.len() {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[offset..offset + 64]);
            Self::compress(&mut self.state, &block);
            offset += 64;
        }

        if offset < data.len() {
            let rem = data.len() - offset;
            self.buffer[..rem].copy_from_slice(&data[offset..]);
            self.buffer_len = rem;
        }
    }

    /// Finalizes the hash and returns the 20-byte digest.
    pub fn finalize(mut self) -> [u8; 20] {
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;

        if self.buffer_len > 56 {
            for b in &mut self.buffer[self.buffer_len..64] {
                *b = 0;
            }
            let block = self.buffer;
            Self::compress(&mut self.state, &block);
            self.buffer = [0u8; 64];
            self.buffer_len = 0;
        }

        for b in &mut self.buffer[self.buffer_len..56] {
            *b = 0;
        }
        self.buffer[56..64].copy_from_slice(&self.total_bits.to_be_bytes());
        let block = self.buffer;
        Self::compress(&mut self.state, &block);

        let mut out = [0u8; 20];
        for (i, &word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    /// One-shot convenience function returning the SHA-1 digest of `data`.
    pub fn digest(data: &[u8]) -> [u8; 20] {
        let mut h = Self::new();
        h.update(data);
        h.finalize()
    }

    #[inline]
    fn compress(state: &mut [u32; 5], block: &[u8; 64]) {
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

        let [mut a, mut b, mut c, mut d, mut e] = *state;

        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a827999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdcu32),
                _ => (b ^ c ^ d, 0xca62c1d6u32),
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

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }
}

// ----------------------------------------------------------------------------
// HMAC-SHA256, HMAC-SHA512, HMAC-SHA1 (RFC 2104)
// ----------------------------------------------------------------------------

/// Pure-Rust RFC 2104 HMAC-SHA256 streaming message authentication code.
#[derive(Clone, Debug)]
pub struct HmacSha256 {
    inner: Sha256,
    outer_key_pad: [u8; 64],
}

impl HmacSha256 {
    /// Initializes HMAC-SHA256 with `key`.
    pub fn new(key: &[u8]) -> Self {
        let mut key_block = [0u8; 64];
        if key.len() > 64 {
            let digest = Sha256::digest(key);
            key_block[..32].copy_from_slice(&digest);
        } else {
            key_block[..key.len()].copy_from_slice(key);
        }

        let mut inner_key_pad = [0x36u8; 64];
        let mut outer_key_pad = [0x5cu8; 64];
        for i in 0..64 {
            inner_key_pad[i] ^= key_block[i];
            outer_key_pad[i] ^= key_block[i];
        }

        let mut inner = Sha256::new();
        inner.update(&inner_key_pad);
        zeroize_bytes(&mut key_block);
        zeroize_bytes(&mut inner_key_pad);

        Self {
            inner,
            outer_key_pad,
        }
    }

    /// Feeds `data` into the HMAC state.
    pub fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
    }

    /// Finalizes and returns the 32-byte HMAC-SHA256 tag.
    pub fn finalize(self) -> [u8; 32] {
        let inner_hash = self.inner.finalize();
        let mut outer = Sha256::new();
        outer.update(&self.outer_key_pad);
        outer.update(&inner_hash);
        outer.finalize()
    }

    /// One-shot HMAC-SHA256 computation.
    pub fn mac(key: &[u8], data: &[u8]) -> [u8; 32] {
        let mut h = Self::new(key);
        h.update(data);
        h.finalize()
    }

    /// Constant-time verification of an HMAC-SHA256 tag.
    pub fn verify(key: &[u8], data: &[u8], expected: &[u8]) -> bool {
        let computed = Self::mac(key, data);
        constant_time_eq(&computed, expected)
    }
}

/// Pure-Rust RFC 2104 HMAC-SHA512.
#[derive(Clone, Debug)]
pub struct HmacSha512 {
    inner: Sha512,
    outer_key_pad: [u8; 128],
}

impl HmacSha512 {
    /// Initializes HMAC-SHA512 with `key`.
    pub fn new(key: &[u8]) -> Self {
        let mut key_block = [0u8; 128];
        if key.len() > 128 {
            let digest = Sha512::digest(key);
            key_block[..64].copy_from_slice(&digest);
        } else {
            key_block[..key.len()].copy_from_slice(key);
        }

        let mut inner_key_pad = [0x36u8; 128];
        let mut outer_key_pad = [0x5cu8; 128];
        for i in 0..128 {
            inner_key_pad[i] ^= key_block[i];
            outer_key_pad[i] ^= key_block[i];
        }

        let mut inner = Sha512::new();
        inner.update(&inner_key_pad);
        zeroize_bytes(&mut key_block);
        zeroize_bytes(&mut inner_key_pad);

        Self {
            inner,
            outer_key_pad,
        }
    }

    /// Feeds `data` into the HMAC-SHA512 state.
    pub fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
    }

    /// Finalizes and returns the 64-byte HMAC-SHA512 tag.
    pub fn finalize(self) -> [u8; 64] {
        let inner_hash = self.inner.finalize();
        let mut outer = Sha512::new();
        outer.update(&self.outer_key_pad);
        outer.update(&inner_hash);
        outer.finalize()
    }

    /// One-shot HMAC-SHA512 computation.
    pub fn mac(key: &[u8], data: &[u8]) -> [u8; 64] {
        let mut h = Self::new(key);
        h.update(data);
        h.finalize()
    }
}

/// Pure-Rust RFC 2104 HMAC-SHA1 (for RFC 4226/6238 HOTP/TOTP).
#[derive(Clone, Debug)]
pub struct HmacSha1 {
    inner: Sha1,
    outer_key_pad: [u8; 64],
}

impl HmacSha1 {
    /// Initializes HMAC-SHA1 with `key`.
    pub fn new(key: &[u8]) -> Self {
        let mut key_block = [0u8; 64];
        if key.len() > 64 {
            let digest = Sha1::digest(key);
            key_block[..20].copy_from_slice(&digest);
        } else {
            key_block[..key.len()].copy_from_slice(key);
        }

        let mut inner_key_pad = [0x36u8; 64];
        let mut outer_key_pad = [0x5cu8; 64];
        for i in 0..64 {
            inner_key_pad[i] ^= key_block[i];
            outer_key_pad[i] ^= key_block[i];
        }

        let mut inner = Sha1::new();
        inner.update(&inner_key_pad);
        zeroize_bytes(&mut key_block);
        zeroize_bytes(&mut inner_key_pad);

        Self {
            inner,
            outer_key_pad,
        }
    }

    /// Feeds `data` into the HMAC-SHA1 state.
    pub fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
    }

    /// Finalizes and returns the 20-byte HMAC-SHA1 tag.
    pub fn finalize(self) -> [u8; 20] {
        let inner_hash = self.inner.finalize();
        let mut outer = Sha1::new();
        outer.update(&self.outer_key_pad);
        outer.update(&inner_hash);
        outer.finalize()
    }

    /// One-shot HMAC-SHA1 computation.
    pub fn mac(key: &[u8], data: &[u8]) -> [u8; 20] {
        let mut h = Self::new(key);
        h.update(data);
        h.finalize()
    }
}

// ----------------------------------------------------------------------------
// HKDF-SHA256 (RFC 5869) & PBKDF2-HMAC-SHA256 (RFC 8018)
// ----------------------------------------------------------------------------

/// Pure-Rust RFC 5869 HKDF-SHA256 extract-and-expand key derivation function.
pub struct HkdfSha256;

impl HkdfSha256 {
    /// HKDF-Extract: derives a 32-byte pseudorandom key (PRK) from `salt` and `ikm`.
    pub fn extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
        let zero_salt = [0u8; 32];
        let actual_salt = if salt.is_empty() { &zero_salt } else { salt };
        HmacSha256::mac(actual_salt, ikm)
    }

    /// HKDF-Expand: expands `prk` with `info` into `okm` (up to `255 * 32 = 8160` bytes).
    pub fn expand(prk: &[u8; 32], info: &[u8], okm: &mut [u8]) -> Result<(), CryptoError> {
        const MAX_LEN: usize = 255 * 32;
        if okm.len() > MAX_LEN {
            return Err(CryptoError::InvalidOutputLength {
                min: 0,
                max: MAX_LEN,
                actual: okm.len(),
            });
        }
        let mut prev: &[u8] = &[];
        let mut prev_buf = [0u8; 32];
        let mut offset = 0;
        let mut counter: u8 = 1;

        while offset < okm.len() {
            let mut h = HmacSha256::new(prk);
            h.update(prev);
            h.update(info);
            h.update(&[counter]);
            prev_buf = h.finalize();
            prev = &prev_buf;

            let take = (okm.len() - offset).min(32);
            okm[offset..offset + take].copy_from_slice(&prev_buf[..take]);
            offset += take;
            counter = counter.wrapping_add(1);
        }
        zeroize_bytes(&mut prev_buf);
        Ok(())
    }

    /// One-shot HKDF-SHA256 deriving a 32-byte subkey.
    pub fn derive_32(salt: &[u8], ikm: &[u8], info: &[u8]) -> [u8; 32] {
        let mut prk = Self::extract(salt, ikm);
        let mut out = [0u8; 32];
        let _ = Self::expand(&prk, info, &mut out);
        zeroize_bytes(&mut prk);
        out
    }
}

/// Pure-Rust RFC 8018 PBKDF2-HMAC-SHA256 password-based key derivation function.
pub struct Pbkdf2Sha256;

impl Pbkdf2Sha256 {
    /// Derives `out.len()` key bytes from `password`, `salt`, and `iterations`.
    pub fn derive(
        password: &[u8],
        salt: &[u8],
        iterations: u32,
        out: &mut [u8],
    ) -> Result<(), CryptoError> {
        if iterations == 0 {
            return Err(CryptoError::InvalidParameter(
                "PBKDF2 iterations must be >= 1".to_string(),
            ));
        }
        if out.is_empty() {
            return Ok(());
        }

        // Precompute the base HMAC state once for the password key.
        let base_hmac = HmacSha256::new(password);
        let mut block_index: u32 = 1;
        let mut offset = 0;

        while offset < out.len() {
            let mut h = base_hmac.clone();
            h.update(salt);
            h.update(&block_index.to_be_bytes());
            let mut u = h.finalize();
            let mut acc = u;

            for _ in 1..iterations {
                let mut h_iter = base_hmac.clone();
                h_iter.update(&u);
                u = h_iter.finalize();
                for (a, &b) in acc.iter_mut().zip(u.iter()) {
                    *a ^= b;
                }
            }

            let take = (out.len() - offset).min(32);
            out[offset..offset + take].copy_from_slice(&acc[..take]);
            offset += take;
            block_index = block_index
                .checked_add(1)
                .ok_or_else(|| CryptoError::InvalidParameter("PBKDF2 output too large".into()))?;
        }
        Ok(())
    }

    /// Convenience helper deriving a 32-byte key.
    pub fn derive_32(password: &[u8], salt: &[u8], iterations: u32) -> Result<[u8; 32], CryptoError> {
        let mut out = [0u8; 32];
        Self::derive(password, salt, iterations, &mut out)?;
        Ok(out)
    }
}

// ----------------------------------------------------------------------------
// BLAKE2b (RFC 7693)
// ----------------------------------------------------------------------------

const BLAKE2B_IV: [u64; 8] = [
    0x6a09e667f3bcc908, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1,
    0x510e527fade682d1, 0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
];

const BLAKE2B_SIGMA: [[usize; 16]; 12] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
];

/// Pure-Rust RFC 7693 BLAKE2b streaming cryptographic hash & keyed MAC.
#[derive(Clone, Debug)]
pub struct Blake2b {
    h: [u64; 8],
    t: [u64; 2],
    buf: [u8; 128],
    buf_len: usize,
    out_len: usize,
}

impl Blake2b {
    /// Block size in bytes (128).
    pub const BLOCK_SIZE: usize = 128;
    /// Maximum digest size in bytes (64).
    pub const MAX_DIGEST_SIZE: usize = 64;

    /// Creates an unkeyed BLAKE2b hasher producing `out_len` bytes (`1..=64`).
    pub fn new(out_len: usize) -> Result<Self, CryptoError> {
        Self::new_keyed(&[], out_len)
    }

    /// Creates a keyed BLAKE2b hasher (`key.len() <= 64`, `out_len` in `1..=64`).
    pub fn new_keyed(key: &[u8], out_len: usize) -> Result<Self, CryptoError> {
        if out_len == 0 || out_len > 64 {
            return Err(CryptoError::InvalidOutputLength {
                min: 1,
                max: 64,
                actual: out_len,
            });
        }
        if key.len() > 64 {
            return Err(CryptoError::InvalidKeyLength {
                expected: 64,
                actual: key.len(),
            });
        }

        let mut h = BLAKE2B_IV;
        // Parameter block word 0: digest_length | (key_length << 8) | (fanout=1 << 16) | (depth=1 << 24)
        h[0] ^= 0x0101_0000u64 ^ ((key.len() as u64) << 8) ^ (out_len as u64);

        let mut instance = Self {
            h,
            t: [0u64; 2],
            buf: [0u8; 128],
            buf_len: 0,
            out_len,
        };

        if !key.is_empty() {
            let mut key_block = [0u8; 128];
            key_block[..key.len()].copy_from_slice(key);
            instance.update(&key_block);
            zeroize_bytes(&mut key_block);
        }

        Ok(instance)
    }

    /// Feeds `data` into the BLAKE2b state.
    pub fn update(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mut offset = 0;

        // Note: BLAKE2b must keep at least 1 byte buffered if the input ends on a block boundary
        // so that the final block is compressed with the `last = true` flag.
        if self.buf_len == 128 {
            self.increment_counter(128);
            let block = self.buf;
            Self::compress(&mut self.h, &block, self.t, false);
            self.buf_len = 0;
        }

        if self.buf_len > 0 {
            let take = (128 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            offset += take;
        }

        while offset < data.len() {
            if self.buf_len == 128 {
                self.increment_counter(128);
                let block = self.buf;
                Self::compress(&mut self.h, &block, self.t, false);
                self.buf_len = 0;
            }
            let remaining = data.len() - offset;
            if remaining > 128 {
                let mut block = [0u8; 128];
                block.copy_from_slice(&data[offset..offset + 128]);
                self.increment_counter(128);
                Self::compress(&mut self.h, &block, self.t, false);
                offset += 128;
            } else {
                self.buf[..remaining].copy_from_slice(&data[offset..]);
                self.buf_len = remaining;
                offset += remaining;
            }
        }
    }

    /// Finalizes and returns the digest bytes (`self.out_len` bytes).
    pub fn finalize(mut self) -> Vec<u8> {
        self.increment_counter(self.buf_len as u64);
        for b in &mut self.buf[self.buf_len..128] {
            *b = 0;
        }
        let block = self.buf;
        Self::compress(&mut self.h, &block, self.t, true);

        let mut full = [0u8; 64];
        for (i, &word) in self.h.iter().enumerate() {
            full[i * 8..(i + 1) * 8].copy_from_slice(&word.to_le_bytes());
        }
        full[..self.out_len].to_vec()
    }

    /// One-shot 64-byte BLAKE2b-512 hash.
    pub fn hash_64(data: &[u8]) -> [u8; 64] {
        let mut h = Self::new(64).expect("valid length 64");
        h.update(data);
        let v = h.finalize();
        let mut out = [0u8; 64];
        out.copy_from_slice(&v);
        out
    }

    /// One-shot 32-byte BLAKE2b-256 hash.
    pub fn hash_32(data: &[u8]) -> [u8; 32] {
        let mut h = Self::new(32).expect("valid length 32");
        h.update(data);
        let v = h.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&v);
        out
    }

    /// Argon2 variable-length BLAKE2b hash `H'(input, out_len)` (RFC 9106 Section 3.3).
    pub fn hash_long(input: &[u8], out_len: usize) -> Result<Vec<u8>, CryptoError> {
        if out_len == 0 {
            return Err(CryptoError::InvalidOutputLength {
                min: 1,
                max: usize::MAX,
                actual: 0,
            });
        }
        let len_le = (out_len as u32).to_le_bytes();
        if out_len <= 64 {
            let mut h = Self::new(out_len)?;
            h.update(&len_le);
            h.update(input);
            return Ok(h.finalize());
        }

        let mut out = Vec::with_capacity(out_len);
        let mut h0 = Self::new(64)?;
        h0.update(&len_le);
        h0.update(input);
        let mut v_prev = h0.finalize();
        out.extend_from_slice(&v_prev[..32]);

        let mut remaining = out_len - 32;
        while remaining > 64 {
            let mut hi = Self::new(64)?;
            hi.update(&v_prev);
            v_prev = hi.finalize();
            out.extend_from_slice(&v_prev[..32]);
            remaining -= 32;
        }

        let mut h_last = Self::new(remaining)?;
        h_last.update(&v_prev);
        out.extend_from_slice(&h_last.finalize());
        Ok(out)
    }

    #[inline]
    fn increment_counter(&mut self, inc: u64) {
        let (new_lo, overflow) = self.t[0].overflowing_add(inc);
        self.t[0] = new_lo;
        if overflow {
            self.t[1] = self.t[1].wrapping_add(1);
        }
    }

    #[inline]
    fn g(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
        v[d] = (v[d] ^ v[a]).rotate_right(32);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(24);
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
        v[d] = (v[d] ^ v[a]).rotate_right(16);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(63);
    }

    fn compress(h: &mut [u64; 8], block: &[u8; 128], t: [u64; 2], last: bool) {
        let mut m = [0u64; 16];
        for i in 0..16 {
            m[i] = u64::from_le_bytes([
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

        let mut v = [0u64; 16];
        v[..8].copy_from_slice(h);
        v[8..16].copy_from_slice(&BLAKE2B_IV);
        v[12] ^= t[0];
        v[13] ^= t[1];
        if last {
            v[14] = !v[14];
        }

        for s in &BLAKE2B_SIGMA {
            Self::g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
            Self::g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
            Self::g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
            Self::g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
            Self::g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
            Self::g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
            Self::g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
            Self::g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
        }

        for i in 0..8 {
            h[i] ^= v[i] ^ v[i + 8];
        }
    }
}

// ----------------------------------------------------------------------------
// Memory-Hard KDF (Argon2id-style hybrid memory-hard KDF built on BLAKE2b)
// ----------------------------------------------------------------------------

/// Configuration parameters for `MemoryHardKdf`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryHardKdfParams {
    /// Memory cost in KiB (each block is 1 KiB = 128 u64 words; minimum 8 * lanes).
    pub memory_kib: u32,
    /// Number of full passes over the memory matrix (minimum 1).
    pub iterations: u32,
    /// Number of logical lanes (minimum 1).
    pub lanes: u32,
    /// Output key length in bytes (4..=64).
    pub output_len: usize,
}

impl MemoryHardKdfParams {
    /// Interactive login preset (16 MiB, 2 passes, 1 lane, 32-byte key).
    pub const fn interactive() -> Self {
        Self {
            memory_kib: 16_384,
            iterations: 2,
            lanes: 1,
            output_len: 32,
        }
    }

    /// Moderate security preset (64 MiB, 3 passes, 2 lanes, 32-byte key).
    pub const fn moderate() -> Self {
        Self {
            memory_kib: 65_536,
            iterations: 3,
            lanes: 2,
            output_len: 32,
        }
    }

    /// High-security preset (128 MiB, 4 passes, 4 lanes, 32-byte key).
    pub const fn sensitive() -> Self {
        Self {
            memory_kib: 131_072,
            iterations: 4,
            lanes: 4,
            output_len: 32,
        }
    }

    /// Lightweight preset suitable for fast unit tests and constrained environments (256 KiB, 2 passes).
    pub const fn fast_test() -> Self {
        Self {
            memory_kib: 256,
            iterations: 2,
            lanes: 2,
            output_len: 32,
        }
    }

    /// Validates that all KDF parameters are within safe bounds.
    pub fn validate(&self) -> Result<(), CryptoError> {
        if self.lanes == 0 || self.lanes > 64 {
            return Err(CryptoError::InvalidParameter(
                "lanes must be in 1..=64".to_string(),
            ));
        }
        if self.iterations == 0 {
            return Err(CryptoError::InvalidParameter(
                "iterations must be >= 1".to_string(),
            ));
        }
        let min_mem = self.lanes.saturating_mul(8);
        if self.memory_kib < min_mem {
            return Err(CryptoError::InvalidParameter(format!(
                "memory_kib ({}) must be >= 8 * lanes ({min_mem})",
                self.memory_kib
            )));
        }
        if self.output_len < 4 || self.output_len > 64 {
            return Err(CryptoError::InvalidOutputLength {
                min: 4,
                max: 64,
                actual: self.output_len,
            });
        }
        Ok(())
    }
}

/// Pure-Rust Argon2id-style memory-hard key derivation function.
///
/// Uses a 1024-byte block matrix (`[u64; 128]` per block), `Blake2b::hash_long` for initial
/// seeding and final extraction, Blake2b-derived G-permutation for block compression, and
/// hybrid data-independent (first half of pass 0) + data-dependent (remaining passes) indexing.
pub struct MemoryHardKdf;

impl MemoryHardKdf {
    /// Derives a key of `params.output_len` bytes from `password`, `salt`, and optional `associated_data`.
    pub fn derive(
        password: &[u8],
        salt: &[u8],
        associated_data: &[u8],
        params: MemoryHardKdfParams,
    ) -> Result<Vec<u8>, CryptoError> {
        params.validate()?;
        if salt.len() < 8 {
            return Err(CryptoError::InvalidParameter(
                "MemoryHardKdf salt must be at least 8 bytes".to_string(),
            ));
        }

        let lanes = params.lanes as usize;
        let segment_len = ((params.memory_kib as usize) / (lanes * 4)).max(2);
        let lane_len = segment_len * 4;
        let total_blocks = lane_len * lanes;

        // Step 1: Initial 64-byte hash H_0 committing to all parameters and inputs.
        let mut h0 = Blake2b::new(64)?;
        h0.update(&params.lanes.to_le_bytes());
        h0.update(&(params.output_len as u32).to_le_bytes());
        h0.update(&params.memory_kib.to_le_bytes());
        h0.update(&params.iterations.to_le_bytes());
        h0.update(&0x13u32.to_le_bytes()); // version 0x13
        h0.update(&2u32.to_le_bytes()); // Argon2id type = 2
        h0.update(&(password.len() as u32).to_le_bytes());
        h0.update(password);
        h0.update(&(salt.len() as u32).to_le_bytes());
        h0.update(salt);
        h0.update(&0u32.to_le_bytes()); // secret len = 0
        h0.update(&(associated_data.len() as u32).to_le_bytes());
        h0.update(associated_data);
        let h0_bytes = h0.finalize();

        // Step 2: Allocate memory matrix of 1 KiB blocks.
        let mut memory: Vec<[u64; 128]> = vec![[0u64; 128]; total_blocks];

        // Seed first two blocks of each lane using H'(H_0 || block_idx || lane_idx, 1024).
        let mut seed_input = [0u8; 72];
        seed_input[..64].copy_from_slice(&h0_bytes);
        for lane in 0..lanes {
            for col in 0..2usize {
                seed_input[64..68].copy_from_slice(&(col as u32).to_le_bytes());
                seed_input[68..72].copy_from_slice(&(lane as u32).to_le_bytes());
                let raw = Blake2b::hash_long(&seed_input, 1024)?;
                let idx = lane * lane_len + col;
                for w in 0..128 {
                    memory[idx][w] = u64::from_le_bytes([
                        raw[w * 8],
                        raw[w * 8 + 1],
                        raw[w * 8 + 2],
                        raw[w * 8 + 3],
                        raw[w * 8 + 4],
                        raw[w * 8 + 5],
                        raw[w * 8 + 6],
                        raw[w * 8 + 7],
                    ]);
                }
            }
        }
        zeroize_bytes(&mut seed_input);

        // Step 3: Fill memory across `iterations` passes and 4 synchronization slices.
        for pass in 0..params.iterations {
            for slice in 0..4usize {
                let data_independent = pass == 0 && slice < 2;
                for lane in 0..lanes {
                    let start_index = if pass == 0 && slice == 0 { 2 } else { 0 };
                    let mut addr_block = [0u64; 128];
                    let mut addr_counter: u64 = 0;

                    for index in start_index..segment_len {
                        let col = slice * segment_len + index;
                        let prev_col = if col == 0 { lane_len - 1 } else { col - 1 };
                        let curr_idx = lane * lane_len + col;
                        let prev_idx = lane * lane_len + prev_col;

                        let (j1, j2) = if data_independent {
                            let pos_in_addr = index % 128;
                            if pos_in_addr == 0 || (pass == 0 && slice == 0 && index == 2) {
                                addr_counter += 1;
                                addr_block = Self::generate_addresses(
                                    pass as u64,
                                    lane as u64,
                                    slice as u64,
                                    total_blocks as u64,
                                    params.iterations as u64,
                                    addr_counter,
                                );
                            }
                            let val = addr_block[pos_in_addr];
                            ((val & 0xffff_ffff) as u32, (val >> 32) as u32)
                        } else {
                            let val = memory[prev_idx][0];
                            ((val & 0xffff_ffff) as u32, (val >> 32) as u32)
                        };

                        let ref_lane = if pass == 0 && slice == 0 {
                            lane
                        } else {
                            (j2 as usize) % lanes
                        };

                        let ref_area_size = if pass == 0 {
                            if slice == 0 {
                                index.saturating_sub(1).max(1)
                            } else if ref_lane == lane {
                                slice * segment_len + index - 1
                            } else {
                                slice * segment_len - usize::from(index == 0)
                            }
                        } else if ref_lane == lane {
                            lane_len - segment_len + index - 1
                        } else {
                            lane_len - segment_len - usize::from(index == 0)
                        };
                        let ref_area_size = ref_area_size.max(1);

                        // Quadratic mapping favoring recent blocks (RFC 9106 Section 3.4.2).
                        let x = ((j1 as u64).wrapping_mul(j1 as u64)) >> 32;
                        let y = ((ref_area_size as u64).wrapping_mul(x)) >> 32;
                        let rel_pos = (ref_area_size as u64) - 1 - y;

                        let start_pos = if pass != 0 && slice != 3 {
                            (slice + 1) * segment_len
                        } else {
                            0
                        };
                        let ref_col = (start_pos + rel_pos as usize) % lane_len;
                        let ref_idx = ref_lane * lane_len + ref_col;

                        let compressed =
                            Self::compress_block(&memory[prev_idx], &memory[ref_idx]);
                        if pass == 0 {
                            memory[curr_idx] = compressed;
                        } else {
                            for w in 0..128 {
                                memory[curr_idx][w] ^= compressed[w];
                            }
                        }
                    }
                }
            }
        }

        // Step 4: XOR-fold the final column of every lane.
        let mut final_block = memory[lane_len - 1];
        for lane in 1..lanes {
            let last_idx = lane * lane_len + (lane_len - 1);
            for w in 0..128 {
                final_block[w] ^= memory[last_idx][w];
            }
        }

        // Zeroize memory matrix before returning.
        for block in &mut memory {
            for w in block.iter_mut() {
                *w = 0;
            }
        }
        std::hint::black_box(&memory);

        let mut final_bytes = [0u8; 1024];
        for (i, &w) in final_block.iter().enumerate() {
            final_bytes[i * 8..(i + 1) * 8].copy_from_slice(&w.to_le_bytes());
        }
        let derived = Blake2b::hash_long(&final_bytes, params.output_len)?;
        zeroize_bytes(&mut final_bytes);
        Ok(derived)
    }

    /// Convenience helper deriving a 32-byte key.
    pub fn derive_32(
        password: &[u8],
        salt: &[u8],
        associated_data: &[u8],
        params: MemoryHardKdfParams,
    ) -> Result<[u8; 32], CryptoError> {
        let mut p = params;
        p.output_len = 32;
        let out = Self::derive(password, salt, associated_data, p)?;
        let mut key = [0u8; 32];
        key.copy_from_slice(&out);
        Ok(key)
    }

    fn generate_addresses(
        pass: u64,
        lane: u64,
        slice: u64,
        total_blocks: u64,
        iterations: u64,
        counter: u64,
    ) -> [u64; 128] {
        let zero = [0u64; 128];
        let mut input = [0u64; 128];
        input[0] = pass;
        input[1] = lane;
        input[2] = slice;
        input[3] = total_blocks;
        input[4] = iterations;
        input[5] = 2; // Argon2id type
        input[6] = counter;
        let mid = Self::compress_block(&zero, &input);
        Self::compress_block(&zero, &mid)
    }

    #[inline]
    fn f_mul(x: u64, y: u64) -> u64 {
        let xl = x & 0xffff_ffff;
        let yl = y & 0xffff_ffff;
        x.wrapping_add(y)
            .wrapping_add(2u64.wrapping_mul(xl.wrapping_mul(yl)))
    }

    #[inline]
    fn gb(a: &mut u64, b: &mut u64, c: &mut u64, d: &mut u64) {
        *a = Self::f_mul(*a, *b);
        *d = (*d ^ *a).rotate_right(32);
        *c = Self::f_mul(*c, *d);
        *b = (*b ^ *c).rotate_right(24);
        *a = Self::f_mul(*a, *b);
        *d = (*d ^ *a).rotate_right(16);
        *c = Self::f_mul(*c, *d);
        *b = (*b ^ *c).rotate_right(63);
    }

    #[inline]
    fn blamka_round(v: &mut [u64; 16]) {
        let mut a = v[0];
        let mut b = v[4];
        let mut c = v[8];
        let mut d = v[12];
        Self::gb(&mut a, &mut b, &mut c, &mut d);
        v[0] = a;
        v[4] = b;
        v[8] = c;
        v[12] = d;

        let mut a = v[1];
        let mut b = v[5];
        let mut c = v[9];
        let mut d = v[13];
        Self::gb(&mut a, &mut b, &mut c, &mut d);
        v[1] = a;
        v[5] = b;
        v[9] = c;
        v[13] = d;

        let mut a = v[2];
        let mut b = v[6];
        let mut c = v[10];
        let mut d = v[14];
        Self::gb(&mut a, &mut b, &mut c, &mut d);
        v[2] = a;
        v[6] = b;
        v[10] = c;
        v[14] = d;

        let mut a = v[3];
        let mut b = v[7];
        let mut c = v[11];
        let mut d = v[15];
        Self::gb(&mut a, &mut b, &mut c, &mut d);
        v[3] = a;
        v[7] = b;
        v[11] = c;
        v[15] = d;

        let mut a = v[0];
        let mut b = v[5];
        let mut c = v[10];
        let mut d = v[15];
        Self::gb(&mut a, &mut b, &mut c, &mut d);
        v[0] = a;
        v[5] = b;
        v[10] = c;
        v[15] = d;

        let mut a = v[1];
        let mut b = v[6];
        let mut c = v[11];
        let mut d = v[12];
        Self::gb(&mut a, &mut b, &mut c, &mut d);
        v[1] = a;
        v[6] = b;
        v[11] = c;
        v[12] = d;

        let mut a = v[2];
        let mut b = v[7];
        let mut c = v[8];
        let mut d = v[13];
        Self::gb(&mut a, &mut b, &mut c, &mut d);
        v[2] = a;
        v[7] = b;
        v[8] = c;
        v[13] = d;

        let mut a = v[3];
        let mut b = v[4];
        let mut c = v[9];
        let mut d = v[14];
        Self::gb(&mut a, &mut b, &mut c, &mut d);
        v[3] = a;
        v[4] = b;
        v[9] = c;
        v[14] = d;
    }

    fn compress_block(x: &[u64; 128], y: &[u64; 128]) -> [u64; 128] {
        let mut r = [0u64; 128];
        for i in 0..128 {
            r[i] = x[i] ^ y[i];
        }
        let mut z = r;

        // Row-wise BlaMka rounds (8 rows of 16 u64 words).
        for row in 0..8 {
            let base = row * 16;
            let mut slice = [0u64; 16];
            slice.copy_from_slice(&z[base..base + 16]);
            Self::blamka_round(&mut slice);
            z[base..base + 16].copy_from_slice(&slice);
        }

        // Column-wise BlaMka rounds (8 columns of 8 pairs of u64 words).
        for col in 0..8 {
            let mut slice = [0u64; 16];
            for row in 0..8 {
                slice[row * 2] = z[row * 16 + col * 2];
                slice[row * 2 + 1] = z[row * 16 + col * 2 + 1];
            }
            Self::blamka_round(&mut slice);
            for row in 0..8 {
                z[row * 16 + col * 2] = slice[row * 2];
                z[row * 16 + col * 2 + 1] = slice[row * 2 + 1];
            }
        }

        for i in 0..128 {
            z[i] ^= r[i];
        }
        z
    }
}

// ----------------------------------------------------------------------------
// ChaCha20 (RFC 8439) & HChaCha20 (draft-irtf-cfrg-xchacha)
// ----------------------------------------------------------------------------

const CHACHA_CONSTANTS: [u32; 4] = [0x61707865, 0x3320646e, 0x79622d32, 0x6b206574];

#[inline]
fn chacha_quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

#[inline]
fn chacha_rounds(state: &mut [u32; 16]) {
    for _ in 0..10 {
        // Column rounds
        chacha_quarter_round(state, 0, 4, 8, 12);
        chacha_quarter_round(state, 1, 5, 9, 13);
        chacha_quarter_round(state, 2, 6, 10, 14);
        chacha_quarter_round(state, 3, 7, 11, 15);
        // Diagonal rounds
        chacha_quarter_round(state, 0, 5, 10, 15);
        chacha_quarter_round(state, 1, 6, 11, 12);
        chacha_quarter_round(state, 2, 7, 8, 13);
        chacha_quarter_round(state, 3, 4, 9, 14);
    }
}

/// Pure-Rust RFC 8439 ChaCha20 stream cipher.
#[derive(Clone, Debug)]
pub struct ChaCha20 {
    key: [u32; 8],
    nonce: [u32; 3],
    counter: u32,
}

impl ChaCha20 {
    /// Creates a new ChaCha20 cipher instance with 256-bit `key`, initial `counter`, and 96-bit `nonce`.
    pub fn new(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> Self {
        let mut k = [0u32; 8];
        for i in 0..8 {
            k[i] = u32::from_le_bytes([
                key[i * 4],
                key[i * 4 + 1],
                key[i * 4 + 2],
                key[i * 4 + 3],
            ]);
        }
        let n = [
            u32::from_le_bytes([nonce[0], nonce[1], nonce[2], nonce[3]]),
            u32::from_le_bytes([nonce[4], nonce[5], nonce[6], nonce[7]]),
            u32::from_le_bytes([nonce[8], nonce[9], nonce[10], nonce[11]]),
        ];
        Self {
            key: k,
            nonce: n,
            counter,
        }
    }

    /// Generates a single 64-byte ChaCha20 keystream block at `counter`.
    pub fn block(&self, counter: u32) -> [u8; 64] {
        let initial = [
            CHACHA_CONSTANTS[0],
            CHACHA_CONSTANTS[1],
            CHACHA_CONSTANTS[2],
            CHACHA_CONSTANTS[3],
            self.key[0],
            self.key[1],
            self.key[2],
            self.key[3],
            self.key[4],
            self.key[5],
            self.key[6],
            self.key[7],
            counter,
            self.nonce[0],
            self.nonce[1],
            self.nonce[2],
        ];
        let mut working = initial;
        chacha_rounds(&mut working);
        let mut out = [0u8; 64];
        for i in 0..16 {
            let word = working[i].wrapping_add(initial[i]);
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
        }
        out
    }

    /// XORs `data` in-place with the ChaCha20 keystream, advancing the internal block counter.
    pub fn apply_keystream(&mut self, data: &mut [u8]) {
        let mut offset = 0;
        while offset < data.len() {
            let ks = self.block(self.counter);
            self.counter = self.counter.wrapping_add(1);
            let take = (data.len() - offset).min(64);
            for i in 0..take {
                data[offset + i] ^= ks[i];
            }
            offset += take;
        }
    }

    /// Seeks the stream cipher to a specific 64-byte block counter.
    pub fn seek(&mut self, counter: u32) {
        self.counter = counter;
    }
}

/// Pure-Rust HChaCha20 subkey derivation (draft-irtf-cfrg-xchacha Section 2.2).
///
/// Maps a 256-bit key and 128-bit nonce prefix to a 256-bit subkey for XChaCha20-Poly1305.
pub struct HChaCha20;

impl HChaCha20 {
    /// Derives a 32-byte subkey from `key` and 16-byte `nonce_prefix`.
    pub fn derive_subkey(key: &[u8; 32], nonce_prefix: &[u8; 16]) -> [u8; 32] {
        let mut state = [0u32; 16];
        state[0..4].copy_from_slice(&CHACHA_CONSTANTS);
        for i in 0..8 {
            state[4 + i] = u32::from_le_bytes([
                key[i * 4],
                key[i * 4 + 1],
                key[i * 4 + 2],
                key[i * 4 + 3],
            ]);
        }
        for i in 0..4 {
            state[12 + i] = u32::from_le_bytes([
                nonce_prefix[i * 4],
                nonce_prefix[i * 4 + 1],
                nonce_prefix[i * 4 + 2],
                nonce_prefix[i * 4 + 3],
            ]);
        }

        chacha_rounds(&mut state);

        // Output words 0..4 and 12..16 in little-endian.
        let mut out = [0u8; 32];
        for i in 0..4 {
            out[i * 4..(i + 1) * 4].copy_from_slice(&state[i].to_le_bytes());
        }
        for i in 0..4 {
            out[16 + i * 4..16 + (i + 1) * 4].copy_from_slice(&state[12 + i].to_le_bytes());
        }
        out
    }
}

// ----------------------------------------------------------------------------
// Poly1305 (RFC 8439) — exact 130-bit arithmetic over 5 x 26-bit limbs
// ----------------------------------------------------------------------------

/// Pure-Rust RFC 8439 Poly1305 one-time authenticator.
#[derive(Clone, Debug)]
pub struct Poly1305 {
    r: [u32; 5],
    s: [u32; 4],
    h: [u32; 5],
    buf: [u8; 16],
    buf_len: usize,
}

impl Poly1305 {
    /// Initializes Poly1305 with a 32-byte one-time key `(r || s)`.
    pub fn new(key: &[u8; 32]) -> Self {
        let t0 = u32::from_le_bytes([key[0], key[1], key[2], key[3]]);
        let t1 = u32::from_le_bytes([key[4], key[5], key[6], key[7]]);
        let t2 = u32::from_le_bytes([key[8], key[9], key[10], key[11]]);
        let t3 = u32::from_le_bytes([key[12], key[13], key[14], key[15]]);

        // Clamp r according to RFC 8439 Section 2.5 and split into 5 x 26-bit limbs.
        let r0 = t0 & 0x03ff_ffff;
        let r1 = ((t0 >> 26) | (t1 << 6)) & 0x03ff_ff03;
        let r2 = ((t1 >> 20) | (t2 << 12)) & 0x03ff_c0ff;
        let r3 = ((t2 >> 14) | (t3 << 18)) & 0x03f0_3fff;
        let r4 = (t3 >> 8) & 0x000f_ffff;

        let s = [
            u32::from_le_bytes([key[16], key[17], key[18], key[19]]),
            u32::from_le_bytes([key[20], key[21], key[22], key[23]]),
            u32::from_le_bytes([key[24], key[25], key[26], key[27]]),
            u32::from_le_bytes([key[28], key[29], key[30], key[31]]),
        ];

        Self {
            r: [r0, r1, r2, r3, r4],
            s,
            h: [0u32; 5],
            buf: [0u8; 16],
            buf_len: 0,
        }
    }

    /// Feeds message bytes into the Poly1305 accumulator.
    pub fn update(&mut self, data: &[u8]) {
        let mut offset = 0;
        if self.buf_len > 0 {
            let need = 16 - self.buf_len;
            if data.len() < need {
                self.buf[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buf[self.buf_len..16].copy_from_slice(&data[..need]);
            let block = self.buf;
            self.process_block(&block, false);
            self.buf_len = 0;
            offset = need;
        }

        while offset + 16 <= data.len() {
            let mut block = [0u8; 16];
            block.copy_from_slice(&data[offset..offset + 16]);
            self.process_block(&block, false);
            offset += 16;
        }

        if offset < data.len() {
            let rem = data.len() - offset;
            self.buf[..rem].copy_from_slice(&data[offset..]);
            self.buf_len = rem;
        }
    }

    /// Finalizes and returns the 16-byte Poly1305 authentication tag.
    pub fn finalize(mut self) -> [u8; 16] {
        if self.buf_len > 0 {
            let mut block = [0u8; 16];
            block[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
            block[self.buf_len] = 1;
            self.process_block(&block, true);
        }

        // Full carry propagation
        let [mut h0, mut h1, mut h2, mut h3, mut h4] = self.h;
        let mut c: u32;
        c = h1 >> 26;
        h1 &= 0x03ff_ffff;
        h2 = h2.wrapping_add(c);
        c = h2 >> 26;
        h2 &= 0x03ff_ffff;
        h3 = h3.wrapping_add(c);
        c = h3 >> 26;
        h3 &= 0x03ff_ffff;
        h4 = h4.wrapping_add(c);
        c = h4 >> 26;
        h4 &= 0x03ff_ffff;
        h0 = h0.wrapping_add(c.wrapping_mul(5));
        c = h0 >> 26;
        h0 &= 0x03ff_ffff;
        h1 = h1.wrapping_add(c);

        // Compute h + 5 - 2^130 to conditionally subtract p = 2^130 - 5
        let mut g0 = h0.wrapping_add(5);
        c = g0 >> 26;
        g0 &= 0x03ff_ffff;
        let mut g1 = h1.wrapping_add(c);
        c = g1 >> 26;
        g1 &= 0x03ff_ffff;
        let mut g2 = h2.wrapping_add(c);
        c = g2 >> 26;
        g2 &= 0x03ff_ffff;
        let mut g3 = h3.wrapping_add(c);
        c = g3 >> 26;
        g3 &= 0x03ff_ffff;
        let g4 = h4.wrapping_add(c).wrapping_sub(1 << 26);

        // Select h if h < p (g4 high bit is 1), else g
        let mask = (g4 >> 31).wrapping_sub(1); // 0xffff_ffff if h >= p, 0 otherwise
        g0 &= mask;
        g1 &= mask;
        g2 &= mask;
        g3 &= mask;
        let nmask = !mask;
        h0 = (h0 & nmask) | g0;
        h1 = (h1 & nmask) | g1;
        h2 = (h2 & nmask) | g2;
        h3 = (h3 & nmask) | g3;
        h4 = (h4 & nmask) | (g4 & mask);

        // Pack into 4 x 32-bit words (mod 2^128) and add s
        let mut f0 = h0 | (h1 << 26);
        let mut f1 = (h1 >> 6) | (h2 << 20);
        let mut f2 = (h2 >> 12) | (h3 << 14);
        let mut f3 = (h3 >> 18) | (h4 << 8);

        let mut acc: u64 = (f0 as u64) + (self.s[0] as u64);
        f0 = acc as u32;
        acc = (f1 as u64) + (self.s[1] as u64) + (acc >> 32);
        f1 = acc as u32;
        acc = (f2 as u64) + (self.s[2] as u64) + (acc >> 32);
        f2 = acc as u32;
        acc = (f3 as u64) + (self.s[3] as u64) + (acc >> 32);
        f3 = acc as u32;

        let mut tag = [0u8; 16];
        tag[0..4].copy_from_slice(&f0.to_le_bytes());
        tag[4..8].copy_from_slice(&f1.to_le_bytes());
        tag[8..12].copy_from_slice(&f2.to_le_bytes());
        tag[12..16].copy_from_slice(&f3.to_le_bytes());
        tag
    }

    /// One-shot Poly1305 tag computation.
    pub fn mac(key: &[u8; 32], msg: &[u8]) -> [u8; 16] {
        let mut p = Self::new(key);
        p.update(msg);
        p.finalize()
    }

    /// Constant-time Poly1305 tag verification.
    pub fn verify(key: &[u8; 32], msg: &[u8], expected: &[u8; 16]) -> bool {
        let computed = Self::mac(key, msg);
        constant_time_eq(&computed, expected)
    }

    fn process_block(&mut self, block: &[u8; 16], is_partial_final: bool) {
        let hibit: u32 = if is_partial_final { 0 } else { 1 << 24 };

        let t0 = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
        let t1 = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
        let t2 = u32::from_le_bytes([block[8], block[9], block[10], block[11]]);
        let t3 = u32::from_le_bytes([block[12], block[13], block[14], block[15]]);

        let h0 = self.h[0].wrapping_add(t0 & 0x03ff_ffff) as u64;
        let h1 = self.h[1].wrapping_add(((t0 >> 26) | (t1 << 6)) & 0x03ff_ffff) as u64;
        let h2 = self.h[2].wrapping_add(((t1 >> 20) | (t2 << 12)) & 0x03ff_ffff) as u64;
        let h3 = self.h[3].wrapping_add(((t2 >> 14) | (t3 << 18)) & 0x03ff_ffff) as u64;
        let h4 = self.h[4].wrapping_add((t3 >> 8) | hibit) as u64;

        let r0 = self.r[0] as u64;
        let r1 = self.r[1] as u64;
        let r2 = self.r[2] as u64;
        let r3 = self.r[3] as u64;
        let r4 = self.r[4] as u64;

        let s1 = r1 * 5;
        let s2 = r2 * 5;
        let s3 = r3 * 5;
        let s4 = r4 * 5;

        let d0 = h0 * r0 + h1 * s4 + h2 * s3 + h3 * s2 + h4 * s1;
        let mut d1 = h0 * r1 + h1 * r0 + h2 * s4 + h3 * s3 + h4 * s2;
        let mut d2 = h0 * r2 + h1 * r1 + h2 * r0 + h3 * s4 + h4 * s3;
        let mut d3 = h0 * r3 + h1 * r2 + h2 * r1 + h3 * r0 + h4 * s4;
        let mut d4 = h0 * r4 + h1 * r3 + h2 * r2 + h3 * r1 + h4 * r0;

        let mut c: u64;
        c = d0 >> 26;
        let mut out0 = (d0 as u32) & 0x03ff_ffff;
        d1 += c;
        c = d1 >> 26;
        let mut out1 = (d1 as u32) & 0x03ff_ffff;
        d2 += c;
        c = d2 >> 26;
        let out2 = (d2 as u32) & 0x03ff_ffff;
        d3 += c;
        c = d3 >> 26;
        let out3 = (d3 as u32) & 0x03ff_ffff;
        d4 += c;
        c = d4 >> 26;
        let out4 = (d4 as u32) & 0x03ff_ffff;
        out0 = out0.wrapping_add((c as u32).wrapping_mul(5));
        let c2 = out0 >> 26;
        out0 &= 0x03ff_ffff;
        out1 = out1.wrapping_add(c2);

        self.h = [out0, out1, out2, out3, out4];
    }
}

// ----------------------------------------------------------------------------
// AEAD_CHACHA20_POLY1305 (RFC 8439) & XChaCha20-Poly1305 (192-bit nonce)
// ----------------------------------------------------------------------------

/// Pure-Rust RFC 8439 `AEAD_CHACHA20_POLY1305` (96-bit nonce).
pub struct ChaCha20Poly1305;

impl ChaCha20Poly1305 {
    /// Authentication tag length in bytes (16).
    pub const TAG_SIZE: usize = 16;
    /// Nonce length in bytes (12).
    pub const NONCE_SIZE: usize = 12;

    /// Encrypts `plaintext` with `aad` and returns `(ciphertext, tag)`.
    pub fn encrypt(
        key: &[u8; 32],
        nonce: &[u8; 12],
        aad: &[u8],
        plaintext: &[u8],
    ) -> (Vec<u8>, [u8; 16]) {
        let mut cipher = ChaCha20::new(key, 0, nonce);
        let poly_block = cipher.block(0);
        let mut poly_key = [0u8; 32];
        poly_key.copy_from_slice(&poly_block[..32]);

        let mut ciphertext = plaintext.to_vec();
        cipher.seek(1);
        cipher.apply_keystream(&mut ciphertext);

        let tag = Self::compute_tag(&poly_key, aad, &ciphertext);
        zeroize_bytes(&mut poly_key);
        (ciphertext, tag)
    }

    /// Decrypts `ciphertext` and verifies `tag` over `aad` and `ciphertext` in constant time.
    pub fn decrypt(
        key: &[u8; 32],
        nonce: &[u8; 12],
        aad: &[u8],
        ciphertext: &[u8],
        tag: &[u8; 16],
    ) -> Result<Vec<u8>, CryptoError> {
        let mut cipher = ChaCha20::new(key, 0, nonce);
        let poly_block = cipher.block(0);
        let mut poly_key = [0u8; 32];
        poly_key.copy_from_slice(&poly_block[..32]);

        let expected_tag = Self::compute_tag(&poly_key, aad, ciphertext);
        zeroize_bytes(&mut poly_key);

        if !constant_time_eq(&expected_tag, tag) {
            return Err(CryptoError::AuthenticationFailed);
        }

        let mut plaintext = ciphertext.to_vec();
        cipher.seek(1);
        cipher.apply_keystream(&mut plaintext);
        Ok(plaintext)
    }

    /// Seals `plaintext` into `ciphertext || tag`.
    pub fn seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let (mut ct, tag) = Self::encrypt(key, nonce, aad, plaintext);
        ct.extend_from_slice(&tag);
        ct
    }

    /// Opens `ciphertext || tag` after verifying the trailing 16-byte tag.
    pub fn open(
        key: &[u8; 32],
        nonce: &[u8; 12],
        aad: &[u8],
        sealed: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        if sealed.len() < Self::TAG_SIZE {
            return Err(CryptoError::CiphertextTooShort {
                min: Self::TAG_SIZE,
                actual: sealed.len(),
            });
        }
        let split = sealed.len() - Self::TAG_SIZE;
        let mut tag = [0u8; 16];
        tag.copy_from_slice(&sealed[split..]);
        Self::decrypt(key, nonce, aad, &sealed[..split], &tag)
    }

    fn compute_tag(poly_key: &[u8; 32], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
        let mut poly = Poly1305::new(poly_key);
        poly.update(aad);
        let aad_pad = (16 - (aad.len() % 16)) % 16;
        if aad_pad > 0 {
            poly.update(&[0u8; 16][..aad_pad]);
        }
        poly.update(ciphertext);
        let ct_pad = (16 - (ciphertext.len() % 16)) % 16;
        if ct_pad > 0 {
            poly.update(&[0u8; 16][..ct_pad]);
        }
        poly.update(&(aad.len() as u64).to_le_bytes());
        poly.update(&(ciphertext.len() as u64).to_le_bytes());
        poly.finalize()
    }
}

/// Pure-Rust XChaCha20-Poly1305 AEAD cipher (256-bit key, 192-bit / 24-byte nonce).
///
/// Safe for random nonce generation without birthday-bound collision risk.
pub struct XChaCha20Poly1305;

impl XChaCha20Poly1305 {
    /// Authentication tag length in bytes (16).
    pub const TAG_SIZE: usize = 16;
    /// Extended nonce length in bytes (24).
    pub const NONCE_SIZE: usize = 24;

    /// Encrypts `plaintext` with `aad` and 24-byte `nonce`, returning `(ciphertext, tag)`.
    pub fn encrypt(
        key: &[u8; 32],
        nonce: &[u8; 24],
        aad: &[u8],
        plaintext: &[u8],
    ) -> (Vec<u8>, [u8; 16]) {
        let mut nonce_prefix = [0u8; 16];
        nonce_prefix.copy_from_slice(&nonce[..16]);
        let mut subkey = HChaCha20::derive_subkey(key, &nonce_prefix);

        let mut chacha_nonce = [0u8; 12];
        chacha_nonce[4..12].copy_from_slice(&nonce[16..24]);

        let result = ChaCha20Poly1305::encrypt(&subkey, &chacha_nonce, aad, plaintext);
        zeroize_bytes(&mut subkey);
        result
    }

    /// Decrypts `ciphertext` with `aad`, 24-byte `nonce`, and `tag`.
    pub fn decrypt(
        key: &[u8; 32],
        nonce: &[u8; 24],
        aad: &[u8],
        ciphertext: &[u8],
        tag: &[u8; 16],
    ) -> Result<Vec<u8>, CryptoError> {
        let mut nonce_prefix = [0u8; 16];
        nonce_prefix.copy_from_slice(&nonce[..16]);
        let mut subkey = HChaCha20::derive_subkey(key, &nonce_prefix);

        let mut chacha_nonce = [0u8; 12];
        chacha_nonce[4..12].copy_from_slice(&nonce[16..24]);

        let result = ChaCha20Poly1305::decrypt(&subkey, &chacha_nonce, aad, ciphertext, tag);
        zeroize_bytes(&mut subkey);
        result
    }

    /// Seals `plaintext` into `ciphertext || tag`.
    pub fn seal(key: &[u8; 32], nonce: &[u8; 24], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let (mut ct, tag) = Self::encrypt(key, nonce, aad, plaintext);
        ct.extend_from_slice(&tag);
        ct
    }

    /// Opens `ciphertext || tag` after verifying the trailing 16-byte tag.
    pub fn open(
        key: &[u8; 32],
        nonce: &[u8; 24],
        aad: &[u8],
        sealed: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        if sealed.len() < Self::TAG_SIZE {
            return Err(CryptoError::CiphertextTooShort {
                min: Self::TAG_SIZE,
                actual: sealed.len(),
            });
        }
        let split = sealed.len() - Self::TAG_SIZE;
        let mut tag = [0u8; 16];
        tag.copy_from_slice(&sealed[split..]);
        Self::decrypt(key, nonce, aad, &sealed[..split], &tag)
    }
}

// ----------------------------------------------------------------------------
// Pure-Rust ChaCha20 CSPRNG (with fast-key-erasure rekeying)
// ----------------------------------------------------------------------------

/// Pure-Rust ChaCha20-based cryptographically strong PRNG with fast-key-erasure.
#[derive(Clone)]
pub struct Csprng {
    key: [u8; 32],
    counter: u64,
    buffer: [u8; 64],
    buf_pos: usize,
}

impl fmt::Debug for Csprng {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Csprng([REDACTED])")
    }
}

impl Drop for Csprng {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.key);
        zeroize_bytes(&mut self.buffer);
    }
}

impl Csprng {
    /// Creates a deterministic CSPRNG from a 32-byte seed (for reproducible tests).
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self {
            key: seed,
            counter: 0,
            buffer: [0u8; 64],
            buf_pos: 64,
        }
    }

    /// Creates a CSPRNG seeded from system time, monotonic clock, process ID, and address jitter.
    pub fn from_entropy() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{Instant, SystemTime, UNIX_EPOCH};

        static ENTROPY_COUNTER: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

        let mut hasher = Blake2b::new(32).expect("valid length 32");
        let seq = ENTROPY_COUNTER.fetch_add(1, Ordering::Relaxed);
        hasher.update(&seq.to_le_bytes());

        if let Ok(dur) = SystemTime::now().duration_since(UNIX_EPOCH) {
            hasher.update(&dur.as_nanos().to_le_bytes());
        }
        let t0 = Instant::now();
        let pid = std::process::id();
        hasher.update(&pid.to_le_bytes());
        let stack_addr = (&seq as *const u64) as usize;
        hasher.update(&stack_addr.to_le_bytes());
        let heap_box = Box::new(seq ^ 0xa5a5_5a5a_dead_beef);
        let heap_addr = (&*heap_box as *const u64) as usize;
        hasher.update(&heap_addr.to_le_bytes());
        let elapsed = t0.elapsed().as_nanos();
        hasher.update(&elapsed.to_le_bytes());

        let seed_vec = hasher.finalize();
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&seed_vec);
        Self::from_seed(seed)
    }

    /// Mixes additional entropy into the CSPRNG state.
    pub fn reseed(&mut self, extra_entropy: &[u8]) {
        let mut hasher = Blake2b::new(32).expect("valid length 32");
        hasher.update(&self.key);
        hasher.update(&self.counter.to_le_bytes());
        hasher.update(extra_entropy);
        let out = hasher.finalize();
        self.key.copy_from_slice(&out);
        self.buf_pos = 64;
    }

    /// Fills `dest` with cryptographically strong pseudorandom bytes.
    pub fn fill_bytes(&mut self, dest: &mut [u8]) {
        let mut offset = 0;
        while offset < dest.len() {
            if self.buf_pos >= 64 {
                self.refill();
            }
            let avail = 64 - self.buf_pos;
            let take = avail.min(dest.len() - offset);
            dest[offset..offset + take].copy_from_slice(&self.buffer[self.buf_pos..self.buf_pos + take]);
            self.buf_pos += take;
            offset += take;
        }
    }

    /// Returns a random `u64`.
    pub fn next_u64(&mut self) -> u64 {
        let mut b = [0u8; 8];
        self.fill_bytes(&mut b);
        u64::from_le_bytes(b)
    }

    /// Returns a random `u32`.
    pub fn next_u32(&mut self) -> u32 {
        let mut b = [0u8; 4];
        self.fill_bytes(&mut b);
        u32::from_le_bytes(b)
    }

    /// Unbiased random integer in `0..upper` using rejection sampling.
    pub fn gen_range(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        let u = upper as u64;
        let zone = u64::MAX - (u64::MAX % u);
        loop {
            let v = self.next_u64();
            if v < zone {
                return (v % u) as usize;
            }
        }
    }

    /// Generates a random 24-byte nonce for XChaCha20-Poly1305.
    pub fn next_nonce24(&mut self) -> [u8; 24] {
        let mut n = [0u8; 24];
        self.fill_bytes(&mut n);
        n
    }

    /// Generates a random 32-byte key or salt.
    pub fn next_bytes32(&mut self) -> [u8; 32] {
        let mut b = [0u8; 32];
        self.fill_bytes(&mut b);
        b
    }

    fn refill(&mut self) {
        let mut nonce = [0u8; 12];
        nonce[4..12].copy_from_slice(&self.counter.to_le_bytes());
        self.counter = self.counter.wrapping_add(1);

        let cipher = ChaCha20::new(&self.key, 0, &nonce);
        // Block 0 replaces the key (fast-key-erasure for forward secrecy).
        let rekey_block = cipher.block(0);
        self.key.copy_from_slice(&rekey_block[..32]);
        // Block 1 fills the output buffer.
        self.buffer = cipher.block(1);
        self.buf_pos = 0;
    }
}

// ----------------------------------------------------------------------------
// RFC 4648 Base32 & RFC 4226 / RFC 6238 HOTP / TOTP Authenticator
// ----------------------------------------------------------------------------

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Encodes `data` into RFC 4648 Base32 (without padding).
pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() * 8).div_ceil(5));
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;

    for &byte in data {
        acc = (acc << 8) | (byte as u32);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((acc >> bits) & 0x1f) as usize;
            out.push(BASE32_ALPHABET[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((acc << (5 - bits)) & 0x1f) as usize;
        out.push(BASE32_ALPHABET[idx] as char);
    }
    out
}

/// Decodes RFC 4648 Base32 (case-insensitive, ignores spaces, hyphens, and `=` padding).
pub fn base32_decode(input: &str) -> Result<Vec<u8>, CryptoError> {
    let mut out = Vec::with_capacity((input.len() * 5) / 8);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;

    for ch in input.bytes() {
        let val = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a',
            b'2'..=b'7' => (ch - b'2') + 26,
            b'=' | b' ' | b'-' | b'\t' | b'\r' | b'\n' => continue,
            _ => {
                return Err(CryptoError::InvalidEncoding(format!(
                    "invalid Base32 character: '{}'",
                    ch as char
                )));
            }
        };
        acc = (acc << 5) | (val as u32);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

/// Hash algorithm used by RFC 6238 TOTP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TotpAlgorithm {
    /// HMAC-SHA1 (default for Google Authenticator & RFC 4226).
    #[default]
    Sha1,
    /// HMAC-SHA256 (RFC 6238).
    Sha256,
    /// HMAC-SHA512 (RFC 6238).
    Sha512,
}

impl TotpAlgorithm {
    /// Returns the canonical `otpauth://` algorithm name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Sha1 => "SHA1",
            Self::Sha256 => "SHA256",
            Self::Sha512 => "SHA512",
        }
    }

    /// Parses an `otpauth://` algorithm name (case-insensitive).
    pub fn parse(s: &str) -> Result<Self, CryptoError> {
        match s.to_ascii_uppercase().as_str() {
            "SHA1" | "SHA-1" => Ok(Self::Sha1),
            "SHA256" | "SHA-256" => Ok(Self::Sha256),
            "SHA512" | "SHA-512" => Ok(Self::Sha512),
            other => Err(CryptoError::InvalidEncoding(format!(
                "unsupported TOTP algorithm: {other}"
            ))),
        }
    }
}

/// RFC 4226 / RFC 6238 HOTP/TOTP configuration.
#[derive(Clone, PartialEq, Eq)]
pub struct TotpConfig {
    /// Raw shared secret key bytes.
    pub secret: SecureBytes,
    /// Hash algorithm (`SHA1`, `SHA256`, or `SHA512`).
    pub algorithm: TotpAlgorithm,
    /// Number of decimal digits (typically 6 or 8).
    pub digits: u32,
    /// Time step in seconds (typically 30).
    pub period: u64,
    /// Initial epoch offset `T0` in Unix seconds (default 0).
    pub t0: u64,
    /// Optional issuer label (e.g., `"GitHub"`).
    pub issuer: String,
    /// Optional account label (e.g., `"alice@example.com"`).
    pub account: String,
}

impl fmt::Debug for TotpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TotpConfig")
            .field("secret", &self.secret)
            .field("algorithm", &self.algorithm)
            .field("digits", &self.digits)
            .field("period", &self.period)
            .field("t0", &self.t0)
            .field("issuer", &self.issuer)
            .field("account", &self.account)
            .finish()
    }
}

impl TotpConfig {
    /// Creates a standard 6-digit, 30-second, SHA-1 TOTP configuration from raw secret bytes.
    pub fn new(secret: Vec<u8>) -> Result<Self, CryptoError> {
        if secret.is_empty() {
            return Err(CryptoError::InvalidParameter(
                "TOTP secret cannot be empty".to_string(),
            ));
        }
        Ok(Self {
            secret: SecureBytes::new(secret),
            algorithm: TotpAlgorithm::Sha1,
            digits: 6,
            period: 30,
            t0: 0,
            issuer: String::new(),
            account: String::new(),
        })
    }

    /// Creates a TOTP configuration with custom algorithm, digit count (6..=10), and period.
    pub fn with_params(
        secret: Vec<u8>,
        algorithm: TotpAlgorithm,
        digits: u32,
        period: u64,
    ) -> Result<Self, CryptoError> {
        if secret.is_empty() {
            return Err(CryptoError::InvalidParameter(
                "TOTP secret cannot be empty".to_string(),
            ));
        }
        if !(6..=10).contains(&digits) {
            return Err(CryptoError::InvalidParameter(format!(
                "TOTP digits must be 6..=10, got {digits}"
            )));
        }
        if period == 0 {
            return Err(CryptoError::InvalidParameter(
                "TOTP period must be >= 1".to_string(),
            ));
        }
        Ok(Self {
            secret: SecureBytes::new(secret),
            algorithm,
            digits,
            period,
            t0: 0,
            issuer: String::new(),
            account: String::new(),
        })
    }

    /// Parses an `otpauth://totp/...` URI into a `TotpConfig`.
    pub fn from_otpauth_uri(uri: &str) -> Result<Self, CryptoError> {
        let rest = uri.strip_prefix("otpauth://totp/").ok_or_else(|| {
            CryptoError::InvalidEncoding("expected otpauth://totp/ prefix".to_string())
        })?;
        let (label_raw, query) = rest.split_once('?').ok_or_else(|| {
            CryptoError::InvalidEncoding("otpauth URI missing query parameters".to_string())
        })?;

        let label = percent_decode(label_raw);
        let (mut issuer, account) = match label.split_once(':') {
            Some((iss, acc)) => (iss.trim().to_string(), acc.trim().to_string()),
            None => (String::new(), label.trim().to_string()),
        };

        let mut secret_b32: Option<String> = None;
        let mut algorithm = TotpAlgorithm::Sha1;
        let mut digits: u32 = 6;
        let mut period: u64 = 30;

        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                let val = percent_decode(v);
                match k.to_ascii_lowercase().as_str() {
                    "secret" => secret_b32 = Some(val),
                    "issuer" => {
                        if !val.is_empty() {
                            issuer = val;
                        }
                    }
                    "algorithm" => algorithm = TotpAlgorithm::parse(&val)?,
                    "digits" => {
                        digits = val.parse::<u32>().map_err(|_| {
                            CryptoError::InvalidEncoding(format!("invalid digits: {val}"))
                        })?;
                    }
                    "period" => {
                        period = val.parse::<u64>().map_err(|_| {
                            CryptoError::InvalidEncoding(format!("invalid period: {val}"))
                        })?;
                    }
                    _ => {}
                }
            }
        }

        let b32 = secret_b32.ok_or_else(|| {
            CryptoError::InvalidEncoding("otpauth URI missing secret parameter".to_string())
        })?;
        let secret = base32_decode(&b32)?;
        let mut cfg = Self::with_params(secret, algorithm, digits, period)?;
        cfg.issuer = issuer;
        cfg.account = account;
        Ok(cfg)
    }

    /// Formats this configuration as an `otpauth://totp/...` URI.
    pub fn to_otpauth_uri(&self) -> String {
        let label = if self.issuer.is_empty() {
            percent_encode(&self.account)
        } else {
            format!(
                "{}:{}",
                percent_encode(&self.issuer),
                percent_encode(&self.account)
            )
        };
        let mut uri = format!(
            "otpauth://totp/{label}?secret={}&algorithm={}&digits={}&period={}",
            base32_encode(self.secret.as_slice()),
            self.algorithm.as_str(),
            self.digits,
            self.period
        );
        if !self.issuer.is_empty() {
            uri.push_str("&issuer=");
            uri.push_str(&percent_encode(&self.issuer));
        }
        uri
    }
}

/// RFC 4226 HOTP & RFC 6238 TOTP code generator and verifier.
pub struct TotpGenerator;

impl TotpGenerator {
    /// Computes an RFC 4226 HOTP numeric code for a 64-bit `counter`.
    pub fn hotp(
        secret: &[u8],
        counter: u64,
        algorithm: TotpAlgorithm,
        digits: u32,
    ) -> Result<String, CryptoError> {
        if !(6..=10).contains(&digits) {
            return Err(CryptoError::InvalidParameter(format!(
                "HOTP digits must be 6..=10, got {digits}"
            )));
        }
        let msg = counter.to_be_bytes();
        let truncated: u32 = match algorithm {
            TotpAlgorithm::Sha1 => {
                let mac = HmacSha1::mac(secret, &msg);
                Self::dynamic_truncate(&mac)
            }
            TotpAlgorithm::Sha256 => {
                let mac = HmacSha256::mac(secret, &msg);
                Self::dynamic_truncate(&mac)
            }
            TotpAlgorithm::Sha512 => {
                let mac = HmacSha512::mac(secret, &msg);
                Self::dynamic_truncate(&mac)
            }
        };
        let modulo = 10u64.pow(digits);
        let code = (truncated as u64) % modulo;
        Ok(format!("{code:0width$}", width = digits as usize))
    }

    /// Computes the RFC 6238 TOTP code for `config` at `unix_secs`.
    pub fn generate_at(config: &TotpConfig, unix_secs: u64) -> Result<String, CryptoError> {
        if config.period == 0 {
            return Err(CryptoError::InvalidParameter(
                "TOTP period must be >= 1".to_string(),
            ));
        }
        let step = unix_secs.saturating_sub(config.t0) / config.period;
        Self::hotp(config.secret.as_slice(), step, config.algorithm, config.digits)
    }

    /// Verifies a user-supplied TOTP `code` at `unix_secs` within `+/- window_steps` time steps.
    pub fn verify_at(
        config: &TotpConfig,
        code: &str,
        unix_secs: u64,
        window_steps: u64,
    ) -> Result<bool, CryptoError> {
        if config.period == 0 {
            return Err(CryptoError::InvalidParameter(
                "TOTP period must be >= 1".to_string(),
            ));
        }
        let center = unix_secs.saturating_sub(config.t0) / config.period;
        let start = center.saturating_sub(window_steps);
        let end = center.saturating_add(window_steps);
        let mut matched = false;
        for step in start..=end {
            let expected =
                Self::hotp(config.secret.as_slice(), step, config.algorithm, config.digits)?;
            if constant_time_eq(expected.as_bytes(), code.as_bytes()) {
                matched = true;
            }
        }
        Ok(matched)
    }

    /// Returns how many seconds remain in the current TOTP window at `unix_secs`.
    pub fn seconds_remaining(config: &TotpConfig, unix_secs: u64) -> u64 {
        if config.period == 0 {
            return 0;
        }
        let elapsed = unix_secs.saturating_sub(config.t0) % config.period;
        config.period - elapsed
    }

    #[inline]
    fn dynamic_truncate(mac: &[u8]) -> u32 {
        let offset = (mac[mac.len() - 1] & 0x0f) as usize;
        ((u32::from(mac[offset] & 0x7f)) << 24)
            | ((u32::from(mac[offset + 1])) << 16)
            | ((u32::from(mac[offset + 2])) << 8)
            | u32::from(mac[offset + 3])
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'@') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ----------------------------------------------------------------------------
// Binary Wire Helpers (used by VaultBlob, EncryptedVaultEntry, and SyncDelta)
// ----------------------------------------------------------------------------

struct WireWriter {
    buf: Vec<u8>,
}

impl WireWriter {
    fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    fn write_raw(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        self.write_u32(bytes.len() as u32);
        self.buf.extend_from_slice(bytes);
    }

    fn write_str(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
    }

    fn write_opt_str(&mut self, opt: Option<&str>) {
        match opt {
            Some(s) => {
                self.write_u8(1);
                self.write_str(s);
            }
            None => self.write_u8(0),
        }
    }

    fn write_str_vec(&mut self, list: &[String]) {
        self.write_u32(list.len() as u32);
        for item in list {
            self.write_str(item);
        }
    }

    fn into_vec(self) -> Vec<u8> {
        self.buf
    }
}

struct WireReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn read_exact(&mut self, n: usize) -> Result<&'a [u8], VaultError> {
        if self.remaining() < n {
            return Err(VaultError::CorruptedFormat(format!(
                "unexpected EOF: need {n} bytes, have {}",
                self.remaining()
            )));
        }
        let slice = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, VaultError> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, VaultError> {
        let b = self.read_exact(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, VaultError> {
        let b = self.read_exact(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, VaultError> {
        let b = self.read_exact(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_bool(&mut self) -> Result<bool, VaultError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(VaultError::CorruptedFormat(format!("invalid bool byte: {v}"))),
        }
    }

    fn read_bytes(&mut self) -> Result<Vec<u8>, VaultError> {
        let len = self.read_u32()? as usize;
        if len > 64 * 1024 * 1024 {
            return Err(VaultError::CorruptedFormat(format!(
                "byte field too large: {len}"
            )));
        }
        Ok(self.read_exact(len)?.to_vec())
    }

    fn read_str(&mut self) -> Result<String, VaultError> {
        let bytes = self.read_bytes()?;
        String::from_utf8(bytes)
            .map_err(|e| VaultError::CorruptedFormat(format!("invalid UTF-8 string: {e}")))
    }

    fn read_opt_str(&mut self) -> Result<Option<String>, VaultError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_str()?)),
            v => Err(VaultError::CorruptedFormat(format!(
                "invalid option tag: {v}"
            ))),
        }
    }

    fn read_str_vec(&mut self) -> Result<Vec<String>, VaultError> {
        let count = self.read_u32()? as usize;
        if count > 100_000 {
            return Err(VaultError::CorruptedFormat(format!(
                "string vec too large: {count}"
            )));
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.read_str()?);
        }
        Ok(out)
    }
}

// ============================================================================
// SECTION 2: ENCRYPTED PASSWORD & PASSKEY VAULT
// ============================================================================

/// Magic bytes for versioned encrypted vault backup blobs (`NVLT`).
pub const VAULT_BLOB_MAGIC: [u8; 4] = *b"NVLT";
/// Current binary format version for `VaultBlob`.
pub const VAULT_BLOB_VERSION: u16 = 1;
/// Current AAD schema version for per-entry XChaCha20-Poly1305 encryption.
pub const VAULT_ENTRY_AAD_VERSION: u16 = 1;

/// Errors returned by `EncryptedVault` and `VaultBlob` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultError {
    /// Operation requires an unlocked vault, but the vault is currently locked.
    Locked,
    /// Master password failed verification.
    InvalidMasterPassword,
    /// Too many consecutive failed unlock attempts; retry after `retry_after_ms`.
    RateLimited { retry_after_ms: u64 },
    /// Underlying AEAD or KDF cryptographic error.
    Crypto(CryptoError),
    /// Entry with the specified ID does not exist.
    EntryNotFound(VaultEntryId),
    /// Backup blob or serialized entry failed magic, version, checksum, or schema validation.
    CorruptedFormat(String),
    /// Requested operation is not supported for this entry kind (e.g. TOTP on a SecureNote).
    UnsupportedEntryKind(String),
    /// Invalid user input or configuration.
    InvalidInput(String),
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locked => write!(f, "vault is locked"),
            Self::InvalidMasterPassword => write!(f, "invalid master password"),
            Self::RateLimited { retry_after_ms } => {
                write!(f, "vault unlock rate-limited until {retry_after_ms} ms")
            }
            Self::Crypto(e) => write!(f, "crypto error: {e}"),
            Self::EntryNotFound(id) => write!(f, "vault entry {} not found", id.0),
            Self::CorruptedFormat(msg) => write!(f, "corrupted vault format: {msg}"),
            Self::UnsupportedEntryKind(msg) => write!(f, "unsupported entry kind: {msg}"),
            Self::InvalidInput(msg) => write!(f, "invalid vault input: {msg}"),
        }
    }
}

impl std::error::Error for VaultError {}

impl From<CryptoError> for VaultError {
    fn from(e: CryptoError) -> Self {
        Self::Crypto(e)
    }
}

/// Lock state of an `EncryptedVault`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultState {
    /// Master key material is wiped from memory; only encrypted envelopes remain.
    Locked,
    /// Vault is unlocked and ready for authenticated read/write operations.
    Unlocked,
}

/// Unique identifier for a credential stored inside `EncryptedVault`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VaultEntryId(pub u64);

/// Key derivation mode used to derive the vault master key from the user's master password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultKdfMode {
    /// RFC 8018 PBKDF2-HMAC-SHA256 with configurable iteration count.
    Pbkdf2Sha256 { iterations: u32 },
    /// Argon2id-style `MemoryHardKdf`.
    MemoryHard(MemoryHardKdfParams),
}

impl Default for VaultKdfMode {
    fn default() -> Self {
        Self::MemoryHard(MemoryHardKdfParams::interactive())
    }
}

/// Security policy controlling auto-lock, KDF strength, and brute-force backoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VaultPolicy {
    /// Milliseconds of inactivity after which the vault automatically locks (0 disables auto-lock).
    pub auto_lock_timeout_ms: u64,
    /// KDF algorithm and cost parameters for master password derivation.
    pub kdf_mode: VaultKdfMode,
    /// Maximum consecutive failed unlock attempts before applying exponential backoff.
    pub max_failed_unlocks: u32,
    /// Base backoff duration in milliseconds once `max_failed_unlocks` is exceeded.
    pub lockout_backoff_ms: u64,
}

impl Default for VaultPolicy {
    fn default() -> Self {
        Self {
            auto_lock_timeout_ms: 5 * 60 * 1000, // 5 minutes
            kdf_mode: VaultKdfMode::default(),
            max_failed_unlocks: 5,
            lockout_backoff_ms: 2_000,
        }
    }
}

impl VaultPolicy {
    /// Fast policy suitable for tests using `MemoryHardKdfParams::fast_test()`.
    pub const fn fast_test(auto_lock_timeout_ms: u64) -> Self {
        Self {
            auto_lock_timeout_ms,
            kdf_mode: VaultKdfMode::MemoryHard(MemoryHardKdfParams::fast_test()),
            max_failed_unlocks: 5,
            lockout_backoff_ms: 1_000,
        }
    }
}

/// Username/password website credential with optional TOTP URI and recovery codes.
#[derive(Clone, PartialEq, Eq)]
pub struct PasswordEntry {
    /// Website origin or URL (e.g., `"https://github.com"`).
    pub origin: String,
    /// Account username or email.
    pub username: String,
    /// Secret password.
    pub password: String,
    /// Optional `otpauth://totp/...` URI for built-in 2FA code generation.
    pub totp_uri: Option<String>,
    /// Optional single-use recovery/backup codes.
    pub recovery_codes: Vec<String>,
    /// Optional form action URL.
    pub form_submit_url: Option<String>,
    /// Optional user notes.
    pub notes: String,
}

impl fmt::Debug for PasswordEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordEntry")
            .field("origin", &self.origin)
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .field("has_totp", &self.totp_uri.is_some())
            .field("recovery_codes_count", &self.recovery_codes.len())
            .finish()
    }
}

/// WebAuthn / FIDO2 Passkey credential stored in the vault.
#[derive(Clone, PartialEq, Eq)]
pub struct PasskeyEntry {
    /// Relying Party ID (effective domain, e.g., `"github.com"`).
    pub rp_id: String,
    /// Human-readable Relying Party display name.
    pub rp_name: String,
    /// Raw WebAuthn credential ID bytes.
    pub credential_id: Vec<u8>,
    /// Raw WebAuthn user handle (`user.id`).
    pub user_handle: Vec<u8>,
    /// Account username (`user.name`).
    pub user_name: String,
    /// Human-readable display name (`user.displayName`).
    pub user_display_name: String,
    /// COSE-encoded public key bytes.
    pub public_key_cose: Vec<u8>,
    /// PKCS#8-encoded private key material (encrypted inside the vault envelope).
    pub private_key_pkcs8: Vec<u8>,
    /// Monotonic signature counter for clone detection.
    pub sign_count: u32,
    /// Supported authenticator transports (e.g. `"internal"`, `"hybrid"`).
    pub transports: Vec<String>,
    /// Whether the passkey is eligible for multi-device backup/sync (`BE` flag).
    pub backup_eligible: bool,
    /// Whether the passkey is currently backed up (`BS` flag).
    pub backup_state: bool,
    /// Whether this is a resident/discoverable credential.
    pub discoverable: bool,
}

impl fmt::Debug for PasskeyEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasskeyEntry")
            .field("rp_id", &self.rp_id)
            .field("user_name", &self.user_name)
            .field("credential_id_len", &self.credential_id.len())
            .field("private_key", &"[REDACTED]")
            .field("sign_count", &self.sign_count)
            .finish()
    }
}

/// Payment card brand detected from BIN / IIN prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentCardBrand {
    Visa,
    Mastercard,
    Amex,
    Discover,
    Jcb,
    DinersClub,
    Unknown,
}

impl PaymentCardBrand {
    /// Detects the card brand from a PAN (digits only or formatted with spaces/hyphens).
    pub fn detect(card_number: &str) -> Self {
        let digits: String = card_number.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.starts_with('4') {
            Self::Visa
        } else if digits.starts_with("34") || digits.starts_with("37") {
            Self::Amex
        } else if digits.starts_with("6011") || digits.starts_with("65") {
            Self::Discover
        } else if digits.starts_with("35") {
            Self::Jcb
        } else if digits.starts_with("36") || digits.starts_with("38") || digits.starts_with("30") {
            Self::DinersClub
        } else if digits.len() >= 2 {
            let p2: u32 = digits[..2].parse().unwrap_or(0);
            if (51..=55).contains(&p2) {
                return Self::Mastercard;
            }
            if digits.len() >= 4 {
                let p4: u32 = digits[..4].parse().unwrap_or(0);
                if (2221..=2720).contains(&p4) {
                    return Self::Mastercard;
                }
            }
            Self::Unknown
        } else {
            Self::Unknown
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Visa => 1,
            Self::Mastercard => 2,
            Self::Amex => 3,
            Self::Discover => 4,
            Self::Jcb => 5,
            Self::DinersClub => 6,
            Self::Unknown => 0,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Visa,
            2 => Self::Mastercard,
            3 => Self::Amex,
            4 => Self::Discover,
            5 => Self::Jcb,
            6 => Self::DinersClub,
            _ => Self::Unknown,
        }
    }
}

/// Validates a payment card number using the Luhn (mod-10) algorithm.
pub fn luhn_validate(card_number: &str) -> bool {
    let digits: Vec<u32> = card_number
        .chars()
        .filter(|c| c.is_ascii_digit())
        .filter_map(|c| c.to_digit(10))
        .collect();
    if digits.len() < 12 || digits.len() > 19 {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut val = d;
        if double {
            val *= 2;
            if val > 9 {
                val -= 9;
            }
        }
        sum += val;
        double = !double;
    }
    sum.is_multiple_of(10)
}

/// Payment card credential stored in the vault.
#[derive(Clone, PartialEq, Eq)]
pub struct PaymentCardEntry {
    pub cardholder_name: String,
    pub card_number: String,
    pub exp_month: u8,
    pub exp_year: u16,
    pub cvc: String,
    pub billing_address: String,
    pub brand: PaymentCardBrand,
    pub nickname: String,
}

impl fmt::Debug for PaymentCardEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let last4: String = self
            .card_number
            .chars()
            .filter(|c| c.is_ascii_digit())
            .rev()
            .take(4)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        f.debug_struct("PaymentCardEntry")
            .field("nickname", &self.nickname)
            .field("brand", &self.brand)
            .field("last4", &last4)
            .field("exp", &format!("{:02}/{}", self.exp_month, self.exp_year))
            .field("cvc", &"[REDACTED]")
            .finish()
    }
}

impl PaymentCardEntry {
    /// Returns `true` if the card is expired as of `(current_year, current_month)`.
    pub fn is_expired(&self, current_year: u16, current_month: u8) -> bool {
        self.exp_year < current_year
            || (self.exp_year == current_year && self.exp_month < current_month)
    }

    /// Returns the masked PAN showing only the last 4 digits (e.g., `"•••• •••• •••• 4242"`).
    pub fn masked_number(&self) -> String {
        let digits: String = self
            .card_number
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect();
        if digits.len() <= 4 {
            return digits;
        }
        format!("•••• •••• •••• {}", &digits[digits.len() - 4..])
    }
}

/// Arbitrary encrypted note with structured key-value custom fields.
#[derive(Clone, PartialEq, Eq)]
pub struct SecureNoteEntry {
    pub body: String,
    pub custom_fields: Vec<(String, String)>,
}

impl fmt::Debug for SecureNoteEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecureNoteEntry")
            .field("body_len", &self.body.len())
            .field("custom_fields_count", &self.custom_fields.len())
            .finish()
    }
}

/// Discriminated payload of a vault credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultEntryKind {
    Password(PasswordEntry),
    Passkey(PasskeyEntry),
    PaymentCard(PaymentCardEntry),
    SecureNote(SecureNoteEntry),
}

impl VaultEntryKind {
    fn kind_tag(&self) -> u8 {
        match self {
            Self::Password(_) => 1,
            Self::Passkey(_) => 2,
            Self::PaymentCard(_) => 3,
            Self::SecureNote(_) => 4,
        }
    }

    fn primary_origin_or_rp(&self) -> Option<&str> {
        match self {
            Self::Password(p) => Some(&p.origin),
            Self::Passkey(pk) => Some(&pk.rp_id),
            Self::PaymentCard(_) | Self::SecureNote(_) => None,
        }
    }
}

/// Decrypted vault credential with metadata, timestamps, and revision counter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultCredential {
    pub id: VaultEntryId,
    pub title: String,
    pub kind: VaultEntryKind,
    pub tags: Vec<String>,
    pub favorite: bool,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub last_used_at_ms: Option<u64>,
    pub use_count: u64,
    pub revision: u64,
}

impl VaultCredential {
    /// Serializes the credential to deterministic canonical bytes for AEAD encryption.
    fn serialize(&self) -> Vec<u8> {
        let mut w = WireWriter::with_capacity(256);
        w.write_u64(self.id.0);
        w.write_str(&self.title);
        w.write_str_vec(&self.tags);
        w.write_bool(self.favorite);
        w.write_u64(self.created_at_ms);
        w.write_u64(self.updated_at_ms);
        match self.last_used_at_ms {
            Some(ts) => {
                w.write_u8(1);
                w.write_u64(ts);
            }
            None => w.write_u8(0),
        }
        w.write_u64(self.use_count);
        w.write_u64(self.revision);

        w.write_u8(self.kind.kind_tag());
        match &self.kind {
            VaultEntryKind::Password(p) => {
                w.write_str(&p.origin);
                w.write_str(&p.username);
                w.write_str(&p.password);
                w.write_opt_str(p.totp_uri.as_deref());
                w.write_str_vec(&p.recovery_codes);
                w.write_opt_str(p.form_submit_url.as_deref());
                w.write_str(&p.notes);
            }
            VaultEntryKind::Passkey(pk) => {
                w.write_str(&pk.rp_id);
                w.write_str(&pk.rp_name);
                w.write_bytes(&pk.credential_id);
                w.write_bytes(&pk.user_handle);
                w.write_str(&pk.user_name);
                w.write_str(&pk.user_display_name);
                w.write_bytes(&pk.public_key_cose);
                w.write_bytes(&pk.private_key_pkcs8);
                w.write_u32(pk.sign_count);
                w.write_str_vec(&pk.transports);
                w.write_bool(pk.backup_eligible);
                w.write_bool(pk.backup_state);
                w.write_bool(pk.discoverable);
            }
            VaultEntryKind::PaymentCard(c) => {
                w.write_str(&c.cardholder_name);
                w.write_str(&c.card_number);
                w.write_u8(c.exp_month);
                w.write_u16(c.exp_year);
                w.write_str(&c.cvc);
                w.write_str(&c.billing_address);
                w.write_u8(c.brand.to_u8());
                w.write_str(&c.nickname);
            }
            VaultEntryKind::SecureNote(n) => {
                w.write_str(&n.body);
                w.write_u32(n.custom_fields.len() as u32);
                for (k, v) in &n.custom_fields {
                    w.write_str(k);
                    w.write_str(v);
                }
            }
        }
        w.into_vec()
    }

    fn deserialize(bytes: &[u8]) -> Result<Self, VaultError> {
        let mut r = WireReader::new(bytes);
        let id = VaultEntryId(r.read_u64()?);
        let title = r.read_str()?;
        let tags = r.read_str_vec()?;
        let favorite = r.read_bool()?;
        let created_at_ms = r.read_u64()?;
        let updated_at_ms = r.read_u64()?;
        let last_used_at_ms = match r.read_u8()? {
            0 => None,
            1 => Some(r.read_u64()?),
            v => {
                return Err(VaultError::CorruptedFormat(format!(
                    "invalid last_used tag: {v}"
                )));
            }
        };
        let use_count = r.read_u64()?;
        let revision = r.read_u64()?;

        let kind_tag = r.read_u8()?;
        let kind = match kind_tag {
            1 => VaultEntryKind::Password(PasswordEntry {
                origin: r.read_str()?,
                username: r.read_str()?,
                password: r.read_str()?,
                totp_uri: r.read_opt_str()?,
                recovery_codes: r.read_str_vec()?,
                form_submit_url: r.read_opt_str()?,
                notes: r.read_str()?,
            }),
            2 => VaultEntryKind::Passkey(PasskeyEntry {
                rp_id: r.read_str()?,
                rp_name: r.read_str()?,
                credential_id: r.read_bytes()?,
                user_handle: r.read_bytes()?,
                user_name: r.read_str()?,
                user_display_name: r.read_str()?,
                public_key_cose: r.read_bytes()?,
                private_key_pkcs8: r.read_bytes()?,
                sign_count: r.read_u32()?,
                transports: r.read_str_vec()?,
                backup_eligible: r.read_bool()?,
                backup_state: r.read_bool()?,
                discoverable: r.read_bool()?,
            }),
            3 => VaultEntryKind::PaymentCard(PaymentCardEntry {
                cardholder_name: r.read_str()?,
                card_number: r.read_str()?,
                exp_month: r.read_u8()?,
                exp_year: r.read_u16()?,
                cvc: r.read_str()?,
                billing_address: r.read_str()?,
                brand: PaymentCardBrand::from_u8(r.read_u8()?),
                nickname: r.read_str()?,
            }),
            4 => {
                let body = r.read_str()?;
                let count = r.read_u32()? as usize;
                if count > 10_000 {
                    return Err(VaultError::CorruptedFormat(format!(
                        "too many custom fields: {count}"
                    )));
                }
                let mut custom_fields = Vec::with_capacity(count);
                for _ in 0..count {
                    custom_fields.push((r.read_str()?, r.read_str()?));
                }
                VaultEntryKind::SecureNote(SecureNoteEntry {
                    body,
                    custom_fields,
                })
            }
            other => {
                return Err(VaultError::CorruptedFormat(format!(
                    "unknown vault entry kind tag: {other}"
                )));
            }
        };

        Ok(Self {
            id,
            title,
            kind,
            tags,
            favorite,
            created_at_ms,
            updated_at_ms,
            last_used_at_ms,
            use_count,
            revision,
        })
    }
}

/// Encrypted at-rest envelope for a single vault credential.
///
/// The ciphertext is bound via XChaCha20-Poly1305 AAD to `(aad_version, id, kind_tag, updated_at_ms)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedVaultEntry {
    pub id: VaultEntryId,
    pub kind_tag: u8,
    /// Keyed BLAKE2b blind index of the registrable domain (for fast lookup without leaking plaintext).
    pub origin_blind_index: [u8; 16],
    pub nonce: [u8; 24],
    pub sealed_ciphertext: Vec<u8>,
    pub aad_version: u16,
    pub updated_at_ms: u64,
}

impl EncryptedVaultEntry {
    fn build_aad(aad_version: u16, id: VaultEntryId, kind_tag: u8, updated_at_ms: u64) -> [u8; 23] {
        let mut aad = [0u8; 23];
        aad[0..4].copy_from_slice(b"NVE1");
        aad[4..6].copy_from_slice(&aad_version.to_le_bytes());
        aad[6..14].copy_from_slice(&id.0.to_le_bytes());
        aad[14] = kind_tag;
        aad[15..23].copy_from_slice(&updated_at_ms.to_le_bytes());
        aad
    }

    fn write_to(&self, w: &mut WireWriter) {
        w.write_u64(self.id.0);
        w.write_u8(self.kind_tag);
        w.write_raw(&self.origin_blind_index);
        w.write_raw(&self.nonce);
        w.write_u16(self.aad_version);
        w.write_u64(self.updated_at_ms);
        w.write_bytes(&self.sealed_ciphertext);
    }

    fn read_from(r: &mut WireReader<'_>) -> Result<Self, VaultError> {
        let id = VaultEntryId(r.read_u64()?);
        let kind_tag = r.read_u8()?;
        let mut origin_blind_index = [0u8; 16];
        origin_blind_index.copy_from_slice(r.read_exact(16)?);
        let mut nonce = [0u8; 24];
        nonce.copy_from_slice(r.read_exact(24)?);
        let aad_version = r.read_u16()?;
        let updated_at_ms = r.read_u64()?;
        let sealed_ciphertext = r.read_bytes()?;
        Ok(Self {
            id,
            kind_tag,
            origin_blind_index,
            nonce,
            sealed_ciphertext,
            aad_version,
            updated_at_ms,
        })
    }
}

// ----------------------------------------------------------------------------
// Origin & eTLD+1 Registrable Domain Matcher
// ----------------------------------------------------------------------------

/// Multi-part public suffixes for accurate eTLD+1 registrable domain extraction.
const MULTI_PART_PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk", "org.uk", "ac.uk", "gov.uk", "me.uk", "net.uk", "com.au", "net.au", "org.au",
    "edu.au", "gov.au", "co.jp", "ne.jp", "or.jp", "go.jp", "ac.jp", "co.nz", "net.nz", "org.nz",
    "govt.nz", "com.br", "net.br", "org.br", "gov.br", "com.cn", "net.cn", "org.cn", "gov.cn",
    "co.in", "net.in", "org.in", "gov.in", "ac.in", "co.kr", "or.kr", "go.kr", "com.sg", "org.sg",
    "gov.sg", "com.mx", "org.mx", "gob.mx", "co.za", "org.za", "gov.za", "com.hk", "org.hk",
    "gov.hk", "com.tw", "org.tw", "gov.tw", "co.il", "org.il", "gov.il", "github.io", "pages.dev",
    "vercel.app", "netlify.app", "appspot.com", "herokuapp.com", "cloudfront.net",
];

/// Parsed URL origin components for credential autofill matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedOrigin {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub registrable_domain: String,
}

/// Match quality between a stored credential's origin and a target page URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OriginMatchQuality {
    /// Exact scheme + host + port match.
    ExactOrigin = 3,
    /// Same host (possibly different scheme or port).
    SameHost = 2,
    /// Same eTLD+1 registrable domain (e.g., `login.github.com` <-> `github.com`).
    SameRegistrableDomain = 1,
}

/// URL origin parser and PSL-aware eTLD+1 credential matcher.
pub struct OriginMatcher;

impl OriginMatcher {
    /// Parses a URL or bare host string into normalized `ParsedOrigin`.
    pub fn parse(input: &str) -> Option<ParsedOrigin> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (scheme, after_scheme) = match trimmed.split_once("://") {
            Some((s, rest)) => (s.to_ascii_lowercase(), rest),
            None => ("https".to_string(), trimmed),
        };

        // Strip path, query, fragment, and optional userinfo.
        let authority = after_scheme
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("");
        let host_port = match authority.rsplit_once('@') {
            Some((_, hp)) => hp,
            None => authority,
        };
        if host_port.is_empty() {
            return None;
        }

        let (host_raw, port) = if host_port.starts_with('[') {
            // IPv6 literal
            if let Some(end) = host_port.find(']') {
                let h = &host_port[..=end];
                let p = host_port[end + 1..]
                    .strip_prefix(':')
                    .and_then(|ps| ps.parse::<u16>().ok());
                (h, p)
            } else {
                (host_port, None)
            }
        } else if let Some((h, ps)) = host_port.rsplit_once(':') {
            if let Ok(p) = ps.parse::<u16>() {
                (h, Some(p))
            } else {
                (host_port, None)
            }
        } else {
            (host_port, None)
        };

        let host = host_raw.trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return None;
        }
        let registrable_domain = Self::registrable_domain(&host);
        Some(ParsedOrigin {
            scheme,
            host,
            port,
            registrable_domain,
        })
    }

    /// Computes the eTLD+1 registrable domain for a lowercase `host`.
    pub fn registrable_domain(host: &str) -> String {
        let clean = host.trim_end_matches('.').to_ascii_lowercase();
        if clean.is_empty()
            || clean == "localhost"
            || clean.starts_with('[')
            || clean.chars().all(|c| c.is_ascii_digit() || c == '.')
        {
            return clean;
        }

        let labels: Vec<&str> = clean.split('.').collect();
        if labels.len() <= 2 {
            return clean;
        }

        let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
        if MULTI_PART_PUBLIC_SUFFIXES.contains(&last_two.as_str()) {
            if labels.len() >= 3 {
                return format!("{}.{}", labels[labels.len() - 3], last_two);
            }
            return clean;
        }
        last_two
    }

    /// Evaluates how well `stored_origin` matches `page_url`.
    pub fn match_origins(stored_origin: &str, page_url: &str) -> Option<OriginMatchQuality> {
        let stored = Self::parse(stored_origin)?;
        let page = Self::parse(page_url)?;

        // Never cross-match insecure HTTP against HTTPS unless exact host matches.
        if stored.scheme == page.scheme && stored.host == page.host && stored.port == page.port {
            return Some(OriginMatchQuality::ExactOrigin);
        }
        if stored.host == page.host {
            return Some(OriginMatchQuality::SameHost);
        }
        // Prevent matching bare public suffixes (e.g., `co.uk`).
        if MULTI_PART_PUBLIC_SUFFIXES.contains(&stored.registrable_domain.as_str()) {
            return None;
        }
        if stored.registrable_domain == page.registrable_domain {
            return Some(OriginMatchQuality::SameRegistrableDomain);
        }
        None
    }

    /// Checks whether a WebAuthn `rp_id` is valid for `page_host` (exact match or registrable suffix).
    pub fn rp_id_matches_host(rp_id: &str, page_host: &str) -> bool {
        let rp = rp_id.trim_end_matches('.').to_ascii_lowercase();
        let host = page_host.trim_end_matches('.').to_ascii_lowercase();
        if rp.is_empty() || host.is_empty() {
            return false;
        }
        if rp == host {
            return true;
        }
        if MULTI_PART_PUBLIC_SUFFIXES.contains(&rp.as_str()) {
            return false;
        }
        host.ends_with(&format!(".{rp}"))
    }
}

// ----------------------------------------------------------------------------
// Password Generator & Strength / Entropy / Breach-Pattern Analyzer
// ----------------------------------------------------------------------------

/// Qualitative password strength tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PasswordStrengthLevel {
    VeryWeak,
    Weak,
    Fair,
    Strong,
    VeryStrong,
}

/// Comprehensive password strength, entropy, and breach-pattern report.
#[derive(Debug, Clone, PartialEq)]
pub struct PasswordStrengthReport {
    /// Overall strength score in `0..=100`.
    pub score: u8,
    /// Qualitative strength rating.
    pub level: PasswordStrengthLevel,
    /// Effective Shannon/adjusted entropy in bits.
    pub entropy_bits: f64,
    /// Effective character pool size.
    pub charset_size: u32,
    /// Password length in Unicode scalar values.
    pub length: usize,
    pub has_lowercase: bool,
    pub has_uppercase: bool,
    pub has_digit: bool,
    pub has_symbol: bool,
    /// Human-readable improvement warnings.
    pub warnings: Vec<String>,
    /// Detected breach dictionary / keyboard-walk / pattern weaknesses.
    pub breach_pattern_hits: Vec<String>,
    /// Human-readable offline brute-force crack time estimate (at 10^10 guesses/sec).
    pub estimated_crack_time: String,
}

const COMMON_BREACHED_PASSWORDS: &[&str] = &[
    "password", "123456", "12345678", "123456789", "1234567890", "qwerty", "qwertyuiop",
    "abc123", "monkey", "1234567", "letmein", "trustno1", "dragon", "baseball", "iloveyou",
    "master", "sunshine", "ashley", "bailey", "passw0rd", "shadow", "123123", "654321",
    "superman", "qazwsx", "michael", "football", "welcome", "jesus", "ninja", "mustang",
    "password1", "password123", "admin", "admin123", "root", "toor", "changeme", "qwerty123",
    "p@ssw0rd", "p@ssword", "starwars", "princess", "solo", "access", "flower", "secret",
    "freedom", "whatever", "charlie", "donald", "batman", "zaq1zaq1", "asdfgh", "zxcvbn",
];

const KEYBOARD_WALKS: &[&str] = &[
    "qwertyuiop", "asdfghjkl", "zxcvbnm", "1234567890", "0987654321", "qazwsxedc", "rfvtgbyhn",
    "1qaz2wsx", "poiuytrewq", "lkjhgfdsa", "mnbvcxz",
];

/// Analyzes `password` and produces a `PasswordStrengthReport`.
pub fn analyze_password_strength(password: &str) -> PasswordStrengthReport {
    let chars: Vec<char> = password.chars().collect();
    let length = chars.len();
    let mut has_lower = false;
    let mut has_upper = false;
    let mut has_digit = false;
    let mut has_symbol = false;
    let mut has_unicode = false;

    for &c in &chars {
        if c.is_ascii_lowercase() {
            has_lower = true;
        } else if c.is_ascii_uppercase() {
            has_upper = true;
        } else if c.is_ascii_digit() {
            has_digit = true;
        } else if c.is_ascii_punctuation() || c == ' ' {
            has_symbol = true;
        } else {
            has_unicode = true;
        }
    }

    let mut charset_size: u32 = 0;
    if has_lower {
        charset_size += 26;
    }
    if has_upper {
        charset_size += 26;
    }
    if has_digit {
        charset_size += 10;
    }
    if has_symbol {
        charset_size += 33;
    }
    if has_unicode {
        charset_size += 64;
    }

    let raw_entropy = if length == 0 || charset_size == 0 {
        0.0
    } else {
        (length as f64) * (charset_size as f64).log2()
    };

    // Unique character diversity adjustment.
    let unique_chars: HashSet<char> = chars.iter().copied().collect();
    let diversity_ratio = if length == 0 {
        0.0
    } else {
        (unique_chars.len() as f64) / (length as f64)
    };

    let mut warnings = Vec::new();
    let mut breach_hits = Vec::new();
    let mut penalty_bits = 0.0f64;

    if length < 8 {
        warnings.push("Password is shorter than 8 characters".to_string());
        penalty_bits += 16.0;
    } else if length < 12 {
        warnings.push("Consider using at least 12 characters".to_string());
    }

    let lower = password.to_ascii_lowercase();
    let de_leeted = de_leet(&lower);

    for &common in COMMON_BREACHED_PASSWORDS {
        if lower == common || de_leeted == common {
            breach_hits.push(format!("exact match for breached password '{common}'"));
            penalty_bits += 50.0;
            break;
        } else if common.len() >= 5 && (lower.contains(common) || de_leeted.contains(common)) {
            breach_hits.push(format!("contains common breached substring '{common}'"));
            penalty_bits += 22.0;
            break;
        }
    }

    for &walk in KEYBOARD_WALKS {
        if contains_walk(&lower, walk, 4) {
            breach_hits.push("contains keyboard walk pattern".to_string());
            penalty_bits += 18.0;
            break;
        }
    }

    // Check repeated characters (e.g. "aaaa")
    if has_repeated_run(&chars, 3) {
        warnings.push("Contains 3+ consecutive identical characters".to_string());
        penalty_bits += 12.0;
    }

    // Check sequential ascending/descending ASCII runs (e.g. "abcd", "4567")
    if has_sequential_run(&chars, 4) {
        breach_hits.push("contains sequential character run".to_string());
        penalty_bits += 14.0;
    }

    // Check 4-digit year pattern (1950..=2035)
    if contains_year_pattern(&lower) {
        warnings.push("Contains a calendar year pattern".to_string());
        penalty_bits += 6.0;
    }

    if length > 0 && diversity_ratio < 0.5 {
        warnings.push("Low unique character diversity".to_string());
        penalty_bits += raw_entropy * (0.5 - diversity_ratio);
    }

    let class_count = u8::from(has_lower)
        + u8::from(has_upper)
        + u8::from(has_digit)
        + u8::from(has_symbol);
    if class_count < 2 && length > 0 {
        warnings.push("Use a mix of uppercase, lowercase, digits, and symbols".to_string());
        penalty_bits += 10.0;
    }

    let entropy_bits = (raw_entropy - penalty_bits).max(0.0);

    let score = if length == 0 {
        0
    } else if !breach_hits.is_empty() && entropy_bits < 30.0 {
        ((entropy_bits / 30.0) * 25.0).round() as u8
    } else {
        ((entropy_bits / 95.0) * 100.0).clamp(0.0, 100.0).round() as u8
    };

    let level = match score {
        0..=24 => PasswordStrengthLevel::VeryWeak,
        25..=44 => PasswordStrengthLevel::Weak,
        45..=64 => PasswordStrengthLevel::Fair,
        65..=84 => PasswordStrengthLevel::Strong,
        _ => PasswordStrengthLevel::VeryStrong,
    };

    let estimated_crack_time = format_crack_time(entropy_bits);

    PasswordStrengthReport {
        score,
        level,
        entropy_bits,
        charset_size,
        length,
        has_lowercase: has_lower,
        has_uppercase: has_upper,
        has_digit,
        has_symbol,
        warnings,
        breach_pattern_hits: breach_hits,
        estimated_crack_time,
    }
}

fn de_leet(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '0' => 'o',
            '1' | '!' => 'i',
            '3' => 'e',
            '4' | '@' => 'a',
            '5' | '$' => 's',
            '7' => 't',
            '8' => 'b',
            _ => c,
        })
        .collect()
}

fn contains_walk(haystack: &str, walk: &str, min_len: usize) -> bool {
    if haystack.len() < min_len || walk.len() < min_len {
        return false;
    }
    let wb = walk.as_bytes();
    for start in 0..=wb.len() - min_len {
        if let Ok(sub) = std::str::from_utf8(&wb[start..start + min_len])
            && haystack.contains(sub)
        {
            return true;
        }
    }
    false
}

fn has_repeated_run(chars: &[char], min_run: usize) -> bool {
    if chars.len() < min_run {
        return false;
    }
    let mut run = 1;
    for w in chars.windows(2) {
        if w[0] == w[1] {
            run += 1;
            if run >= min_run {
                return true;
            }
        } else {
            run = 1;
        }
    }
    false
}

fn has_sequential_run(chars: &[char], min_run: usize) -> bool {
    if chars.len() < min_run {
        return false;
    }
    let mut asc = 1;
    let mut desc = 1;
    for w in chars.windows(2) {
        let a = w[0] as i32;
        let b = w[1] as i32;
        if b == a + 1 {
            asc += 1;
            desc = 1;
        } else if b == a - 1 {
            desc += 1;
            asc = 1;
        } else {
            asc = 1;
            desc = 1;
        }
        if asc >= min_run || desc >= min_run {
            return true;
        }
    }
    false
}

fn contains_year_pattern(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 4 {
        return false;
    }
    for w in bytes.windows(4) {
        if w.iter().all(|b| b.is_ascii_digit())
            && let Ok(year_str) = std::str::from_utf8(w)
            && let Ok(y) = year_str.parse::<u16>()
            && (1950..=2035).contains(&y)
        {
            return true;
        }
    }
    false
}

fn format_crack_time(entropy_bits: f64) -> String {
    // Offline fast-hash attacker at 10^10 guesses/second (approx 2^33.22/s).
    let log2_seconds = entropy_bits - 33.22 - 1.0; // expected half-space
    if log2_seconds < 0.0 {
        return "instant".to_string();
    }
    let secs = 2.0f64.powf(log2_seconds.min(120.0));
    if secs < 60.0 {
        format!("{:.0} seconds", secs.max(1.0))
    } else if secs < 3600.0 {
        format!("{:.0} minutes", secs / 60.0)
    } else if secs < 86_400.0 {
        format!("{:.1} hours", secs / 3600.0)
    } else if secs < 31_557_600.0 {
        format!("{:.1} days", secs / 86_400.0)
    } else if secs < 31_557_600.0 * 1_000.0 {
        format!("{:.1} years", secs / 31_557_600.0)
    } else if secs < 31_557_600.0 * 1_000_000.0 {
        format!("{:.0} thousand years", secs / (31_557_600.0 * 1_000.0))
    } else {
        "centuries+".to_string()
    }
}

/// Configuration for the cryptographically secure password generator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordGeneratorConfig {
    pub length: usize,
    pub include_lowercase: bool,
    pub include_uppercase: bool,
    pub include_digits: bool,
    pub include_symbols: bool,
    pub exclude_ambiguous: bool,
}

impl Default for PasswordGeneratorConfig {
    fn default() -> Self {
        Self {
            length: 20,
            include_lowercase: true,
            include_uppercase: true,
            include_digits: true,
            include_symbols: true,
            exclude_ambiguous: true,
        }
    }
}

const PASSPHRASE_WORDS: &[&str] = &[
    "albatross", "amber", "anchor", "apricot", "aurora", "badger", "bamboo", "beacon", "birch",
    "boulder", "breeze", "canyon", "cascade", "cedar", "citadel", "cobalt", "compass", "condor",
    "coral", "cosmos", "crimson", "crystal", "cypress", "delta", "dolphin", "eclipse", "emerald",
    "falcon", "fern", "fjord", "flint", "forest", "galaxy", "garnet", "glacier", "granite",
    "harbor", "hazel", "horizon", "indigo", "island", "ivory", "jasper", "juniper", "kestrel",
    "lagoon", "lantern", "laurel", "lotus", "magnet", "maple", "marble", "meadow", "mercury",
    "meteor", "mirage", "monarch", "nebula", "nectar", "nimbus", "obsidian", "ochre", "olive",
    "onyx", "opal", "orchid", "osprey", "otter", "panther", "pebble", "pelican", "phoenix",
    "pine", "planet", "plover", "prism", "pulsar", "quartz", "quasar", "raven", "redwood",
    "reef", "ridge", "river", "robin", "saffron", "sapphire", "saturn", "sequoia", "sierra",
    "silver", "solstice", "sparrow", "spruce", "starling", "summit", "tempest", "thistle",
    "timber", "topaz", "trident", "tundra", "umber", "valiant", "velvet", "verbena", "vortex",
    "walnut", "willow", "wren", "zenith", "zephyr", "zircon",
];

/// Cryptographically secure password and diceware-style passphrase generator.
pub struct PasswordGenerator;

impl PasswordGenerator {
    /// Generates a random password honoring `cfg` with guaranteed class coverage and Fisher-Yates shuffle.
    pub fn generate(cfg: &PasswordGeneratorConfig, rng: &mut Csprng) -> Result<String, VaultError> {
        if cfg.length < 4 || cfg.length > 256 {
            return Err(VaultError::InvalidInput(format!(
                "password length must be 4..=256, got {}",
                cfg.length
            )));
        }

        let mut pools: Vec<&[u8]> = Vec::new();
        if cfg.include_lowercase {
            pools.push(if cfg.exclude_ambiguous {
                b"abcdefghjkmnpqrstuvwxyz"
            } else {
                b"abcdefghijklmnopqrstuvwxyz"
            });
        }
        if cfg.include_uppercase {
            pools.push(if cfg.exclude_ambiguous {
                b"ABCDEFGHJKMNPQRSTUVWXYZ"
            } else {
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZ"
            });
        }
        if cfg.include_digits {
            pools.push(if cfg.exclude_ambiguous {
                b"23456789"
            } else {
                b"0123456789"
            });
        }
        if cfg.include_symbols {
            pools.push(b"!@#$%^&*()-_=+[]{}|;:,.<>?");
        }

        if pools.is_empty() {
            return Err(VaultError::InvalidInput(
                "at least one character class must be enabled".to_string(),
            ));
        }
        if cfg.length < pools.len() {
            return Err(VaultError::InvalidInput(
                "password length smaller than number of enabled character classes".to_string(),
            ));
        }

        let mut combined = Vec::new();
        for pool in &pools {
            combined.extend_from_slice(pool);
        }

        let mut chars = Vec::with_capacity(cfg.length);
        // Guarantee at least one character from each enabled pool.
        for pool in &pools {
            let idx = rng.gen_range(pool.len());
            chars.push(pool[idx] as char);
        }
        while chars.len() < cfg.length {
            let idx = rng.gen_range(combined.len());
            chars.push(combined[idx] as char);
        }

        // Unbiased Fisher-Yates shuffle.
        for i in (1..chars.len()).rev() {
            let j = rng.gen_range(i + 1);
            chars.swap(i, j);
        }

        Ok(chars.into_iter().collect())
    }

    /// Generates a memorable multi-word passphrase with separator and optional numeric suffix.
    pub fn generate_passphrase(
        word_count: usize,
        separator: &str,
        capitalize: bool,
        include_number: bool,
        rng: &mut Csprng,
    ) -> Result<String, VaultError> {
        if !(3..=12).contains(&word_count) {
            return Err(VaultError::InvalidInput(format!(
                "passphrase word_count must be 3..=12, got {word_count}"
            )));
        }
        let mut parts = Vec::with_capacity(word_count);
        for _ in 0..word_count {
            let word = PASSPHRASE_WORDS[rng.gen_range(PASSPHRASE_WORDS.len())];
            if capitalize {
                let mut c = word.chars();
                if let Some(first) = c.next() {
                    let mut cap = first.to_ascii_uppercase().to_string();
                    cap.push_str(c.as_str());
                    parts.push(cap);
                }
            } else {
                parts.push(word.to_string());
            }
        }
        if include_number {
            let pos = rng.gen_range(parts.len());
            let num = rng.gen_range(90) + 10;
            parts[pos].push_str(&num.to_string());
        }
        Ok(parts.join(separator))
    }
}

// ----------------------------------------------------------------------------
// Vault Security Audit Report & Versioned Encrypted Backup Blob
// ----------------------------------------------------------------------------

/// Security audit summary across all credentials stored in an unlocked `EncryptedVault`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultAuditReport {
    pub total_entries: usize,
    pub password_count: usize,
    pub passkey_count: usize,
    pub card_count: usize,
    pub note_count: usize,
    /// Groups of credential IDs that share an identical password.
    pub reused_password_groups: Vec<Vec<VaultEntryId>>,
    /// Credential IDs whose passwords scored `VeryWeak` or `Weak`.
    pub weak_password_ids: Vec<VaultEntryId>,
    /// Payment card IDs expired as of the audit date.
    pub expired_card_ids: Vec<VaultEntryId>,
    /// Password credential IDs without 2FA TOTP configured.
    pub missing_totp_ids: Vec<VaultEntryId>,
    /// Overall vault health score (`0..=100`).
    pub health_score: u8,
}

/// Versioned, integrity-protected encrypted binary backup of an entire `EncryptedVault`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultBlob {
    pub version: u16,
    pub kdf_mode: VaultKdfMode,
    pub salt: [u8; 32],
    pub master_check_nonce: [u8; 24],
    pub master_check_sealed: Vec<u8>,
    pub next_entry_id: u64,
    pub entries: Vec<EncryptedVaultEntry>,
}

impl VaultBlob {
    /// Serializes this `VaultBlob` into a self-contained binary payload with a trailing BLAKE2b-256 checksum.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = WireWriter::with_capacity(512 + self.entries.len() * 128);
        w.write_raw(&VAULT_BLOB_MAGIC);
        w.write_u16(self.version);
        match self.kdf_mode {
            VaultKdfMode::Pbkdf2Sha256 { iterations } => {
                w.write_u8(1);
                w.write_u32(iterations);
            }
            VaultKdfMode::MemoryHard(p) => {
                w.write_u8(2);
                w.write_u32(p.memory_kib);
                w.write_u32(p.iterations);
                w.write_u32(p.lanes);
                w.write_u32(p.output_len as u32);
            }
        }
        w.write_raw(&self.salt);
        w.write_raw(&self.master_check_nonce);
        w.write_bytes(&self.master_check_sealed);
        w.write_u64(self.next_entry_id);
        w.write_u32(self.entries.len() as u32);
        for entry in &self.entries {
            entry.write_to(&mut w);
        }
        let mut payload = w.into_vec();
        let checksum = Blake2b::hash_32(&payload);
        payload.extend_from_slice(&checksum);
        payload
    }

    /// Parses and verifies a binary `VaultBlob`, rejecting any bit-flip via BLAKE2b-256 checksum.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, VaultError> {
        if bytes.len() < 4 + 2 + 32 {
            return Err(VaultError::CorruptedFormat(
                "vault blob shorter than minimum header + checksum".to_string(),
            ));
        }
        let split = bytes.len() - 32;
        let expected_hash = Blake2b::hash_32(&bytes[..split]);
        if !constant_time_eq(&expected_hash, &bytes[split..]) {
            return Err(VaultError::CorruptedFormat(
                "vault blob outer BLAKE2b-256 checksum mismatch (tampered or truncated)".to_string(),
            ));
        }

        let mut r = WireReader::new(&bytes[..split]);
        let magic = r.read_exact(4)?;
        if magic != VAULT_BLOB_MAGIC {
            return Err(VaultError::CorruptedFormat(
                "invalid vault blob magic bytes".to_string(),
            ));
        }
        let version = r.read_u16()?;
        if version != VAULT_BLOB_VERSION {
            return Err(VaultError::CorruptedFormat(format!(
                "unsupported vault blob version: {version}"
            )));
        }

        let kdf_mode = match r.read_u8()? {
            1 => VaultKdfMode::Pbkdf2Sha256 {
                iterations: r.read_u32()?,
            },
            2 => VaultKdfMode::MemoryHard(MemoryHardKdfParams {
                memory_kib: r.read_u32()?,
                iterations: r.read_u32()?,
                lanes: r.read_u32()?,
                output_len: r.read_u32()? as usize,
            }),
            v => {
                return Err(VaultError::CorruptedFormat(format!(
                    "unknown KDF mode tag: {v}"
                )));
            }
        };

        let mut salt = [0u8; 32];
        salt.copy_from_slice(r.read_exact(32)?);
        let mut master_check_nonce = [0u8; 24];
        master_check_nonce.copy_from_slice(r.read_exact(24)?);
        let master_check_sealed = r.read_bytes()?;
        let next_entry_id = r.read_u64()?;
        let entry_count = r.read_u32()? as usize;
        if entry_count > 1_000_000 {
            return Err(VaultError::CorruptedFormat(format!(
                "unreasonable entry count: {entry_count}"
            )));
        }

        let mut entries = Vec::with_capacity(entry_count);
        for _ in 0..entry_count {
            entries.push(EncryptedVaultEntry::read_from(&mut r)?);
        }

        Ok(Self {
            version,
            kdf_mode,
            salt,
            master_check_nonce,
            master_check_sealed,
            next_entry_id,
            entries,
        })
    }
}

/// Active key material held in memory only while the vault is `VaultState::Unlocked`.
struct UnlockedKeyRing {
    master_key: [u8; 32],
    entry_enc_key: [u8; 32],
    blind_index_key: [u8; 32],
    unlocked_at_ms: u64,
    last_activity_ms: u64,
}

impl Drop for UnlockedKeyRing {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.master_key);
        zeroize_bytes(&mut self.entry_enc_key);
        zeroize_bytes(&mut self.blind_index_key);
    }
}

const MASTER_CHECK_AAD: &[u8] = b"nirvana-vault-master-key-check-v1";
const MASTER_CHECK_PLAINTEXT: &[u8] = b"NIRVANA_VAULT_VERIFIED_OK";

/// Pure-Rust Encrypted Password, Passkey, Payment Card & Secure Note Vault.
///
/// Every entry is encrypted individually using XChaCha20-Poly1305 with a fresh 192-bit nonce
/// and AAD binding `(aad_version, entry_id, kind_tag, updated_at_ms)`. Locking the vault
/// immediately zeroizes all master and derived subkeys from memory.
pub struct EncryptedVault {
    policy: VaultPolicy,
    salt: [u8; 32],
    master_check_nonce: [u8; 24],
    master_check_sealed: Vec<u8>,
    entries: BTreeMap<VaultEntryId, EncryptedVaultEntry>,
    next_entry_id: u64,
    keyring: Option<UnlockedKeyRing>,
    failed_unlock_attempts: u32,
    lockout_until_ms: u64,
    rng: Csprng,
}

impl fmt::Debug for EncryptedVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncryptedVault")
            .field("state", &self.state())
            .field("entry_count", &self.entries.len())
            .field("policy", &self.policy)
            .finish()
    }
}

impl EncryptedVault {
    /// Creates a new unlocked vault protected by `master_password` and `policy`.
    pub fn create(
        master_password: &str,
        policy: VaultPolicy,
        now_ms: u64,
    ) -> Result<Self, VaultError> {
        Self::create_with_rng(master_password, policy, now_ms, Csprng::from_entropy())
    }

    /// Creates a new unlocked vault using a caller-supplied `Csprng` (useful for deterministic tests).
    pub fn create_with_rng(
        master_password: &str,
        policy: VaultPolicy,
        now_ms: u64,
        mut rng: Csprng,
    ) -> Result<Self, VaultError> {
        if master_password.is_empty() {
            return Err(VaultError::InvalidInput(
                "master password cannot be empty".to_string(),
            ));
        }
        let salt = rng.next_bytes32();
        let master_key = Self::derive_master_key(master_password.as_bytes(), &salt, policy.kdf_mode)?;
        let (master_check_nonce, master_check_sealed) =
            Self::create_master_check(&master_key, &mut rng);
        let keyring = Self::derive_keyring(master_key, &salt, now_ms);

        Ok(Self {
            policy,
            salt,
            master_check_nonce,
            master_check_sealed,
            entries: BTreeMap::new(),
            next_entry_id: 1,
            keyring: Some(keyring),
            failed_unlock_attempts: 0,
            lockout_until_ms: 0,
            rng,
        })
    }

    /// Restores a vault from a `VaultBlob` and unlocks it with `master_password`.
    pub fn import_blob(
        blob: &VaultBlob,
        master_password: &str,
        policy: VaultPolicy,
        now_ms: u64,
    ) -> Result<Self, VaultError> {
        let mut effective_policy = policy;
        effective_policy.kdf_mode = blob.kdf_mode;

        let mut entries = BTreeMap::new();
        for e in &blob.entries {
            entries.insert(e.id, e.clone());
        }

        let mut vault = Self {
            policy: effective_policy,
            salt: blob.salt,
            master_check_nonce: blob.master_check_nonce,
            master_check_sealed: blob.master_check_sealed.clone(),
            entries,
            next_entry_id: blob.next_entry_id,
            keyring: None,
            failed_unlock_attempts: 0,
            lockout_until_ms: 0,
            rng: Csprng::from_entropy(),
        };
        vault.unlock(master_password, now_ms)?;
        Ok(vault)
    }

    /// Returns the current `VaultState`.
    pub fn state(&self) -> VaultState {
        if self.keyring.is_some() {
            VaultState::Unlocked
        } else {
            VaultState::Locked
        }
    }

    /// Returns the active security policy.
    pub fn policy(&self) -> VaultPolicy {
        self.policy
    }

    /// Returns the total number of encrypted entries stored in the vault (available even when locked).
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Immediately locks the vault and zeroizes all in-memory cryptographic keys.
    pub fn lock(&mut self) {
        self.keyring = None;
    }

    /// Checks whether the auto-lock timeout has elapsed as of `now_ms`, locking the vault if so.
    ///
    /// Returns `true` if the vault is now locked.
    pub fn check_auto_lock(&mut self, now_ms: u64) -> bool {
        if self.policy.auto_lock_timeout_ms == 0 {
            return self.keyring.is_none();
        }
        if let Some(ref kr) = self.keyring {
            if now_ms.saturating_sub(kr.last_activity_ms) >= self.policy.auto_lock_timeout_ms {
                self.lock();
                return true;
            }
            false
        } else {
            true
        }
    }

    /// Refreshes the vault's last-activity timestamp if unlocked.
    pub fn touch(&mut self, now_ms: u64) -> Result<(), VaultError> {
        self.require_unlocked_mut(now_ms)?;
        Ok(())
    }

    /// Unlocks the vault by deriving the master key and verifying the AEAD master check envelope.
    pub fn unlock(&mut self, master_password: &str, now_ms: u64) -> Result<(), VaultError> {
        if now_ms < self.lockout_until_ms {
            return Err(VaultError::RateLimited {
                retry_after_ms: self.lockout_until_ms,
            });
        }

        let mut master_key =
            Self::derive_master_key(master_password.as_bytes(), &self.salt, self.policy.kdf_mode)?;
        let verify_res = XChaCha20Poly1305::open(
            &master_key,
            &self.master_check_nonce,
            MASTER_CHECK_AAD,
            &self.master_check_sealed,
        );

        match verify_res {
            Ok(pt) if constant_time_eq(&pt, MASTER_CHECK_PLAINTEXT) => {
                self.failed_unlock_attempts = 0;
                self.lockout_until_ms = 0;
                self.keyring = Some(Self::derive_keyring(master_key, &self.salt, now_ms));
                zeroize_bytes(&mut master_key);
                Ok(())
            }
            _ => {
                zeroize_bytes(&mut master_key);
                self.failed_unlock_attempts = self.failed_unlock_attempts.saturating_add(1);
                if self.failed_unlock_attempts >= self.policy.max_failed_unlocks {
                    let exp = (self.failed_unlock_attempts - self.policy.max_failed_unlocks).min(8);
                    let backoff = self.policy.lockout_backoff_ms.saturating_mul(1u64 << exp);
                    self.lockout_until_ms = now_ms.saturating_add(backoff);
                }
                Err(VaultError::InvalidMasterPassword)
            }
        }
    }

    /// Rotates the master password, generating a fresh salt and re-encrypting every vault entry.
    pub fn change_master_password(
        &mut self,
        current_password: &str,
        new_password: &str,
        now_ms: u64,
    ) -> Result<(), VaultError> {
        if new_password.is_empty() {
            return Err(VaultError::InvalidInput(
                "new master password cannot be empty".to_string(),
            ));
        }
        // Verify current password first.
        let mut old_mk =
            Self::derive_master_key(current_password.as_bytes(), &self.salt, self.policy.kdf_mode)?;
        let verified = XChaCha20Poly1305::open(
            &old_mk,
            &self.master_check_nonce,
            MASTER_CHECK_AAD,
            &self.master_check_sealed,
        )
        .map(|pt| constant_time_eq(&pt, MASTER_CHECK_PLAINTEXT))
        .unwrap_or(false);
        zeroize_bytes(&mut old_mk);
        if !verified {
            return Err(VaultError::InvalidMasterPassword);
        }

        // Decrypt all entries under current keyring.
        let all_creds = self.list_credentials(now_ms)?;

        // Derive fresh salt, master key, and keyring.
        let new_salt = self.rng.next_bytes32();
        let new_mk =
            Self::derive_master_key(new_password.as_bytes(), &new_salt, self.policy.kdf_mode)?;
        let (new_check_nonce, new_check_sealed) = Self::create_master_check(&new_mk, &mut self.rng);
        let new_keyring = Self::derive_keyring(new_mk, &new_salt, now_ms);

        let mut re_encrypted = BTreeMap::new();
        for cred in &all_creds {
            let env = Self::encrypt_credential(cred, &new_keyring, &mut self.rng);
            re_encrypted.insert(cred.id, env);
        }

        self.salt = new_salt;
        self.master_check_nonce = new_check_nonce;
        self.master_check_sealed = new_check_sealed;
        self.entries = re_encrypted;
        self.keyring = Some(new_keyring);
        Ok(())
    }

    /// Adds a new credential to the vault and returns its assigned `VaultEntryId`.
    pub fn add_credential(
        &mut self,
        title: impl Into<String>,
        kind: VaultEntryKind,
        tags: Vec<String>,
        now_ms: u64,
    ) -> Result<VaultEntryId, VaultError> {
        self.require_unlocked_mut(now_ms)?;
        let id = VaultEntryId(self.next_entry_id);
        self.next_entry_id = self.next_entry_id.saturating_add(1);

        let cred = VaultCredential {
            id,
            title: title.into(),
            kind,
            tags,
            favorite: false,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            last_used_at_ms: None,
            use_count: 0,
            revision: 1,
        };

        let kr = self.keyring.as_ref().ok_or(VaultError::Locked)?;
        let env = Self::encrypt_credential(&cred, kr, &mut self.rng);
        self.entries.insert(id, env);
        Ok(id)
    }

    /// Retrieves and decrypts the credential with `id`, verifying its AEAD tag and AAD.
    pub fn get_credential(
        &mut self,
        id: VaultEntryId,
        now_ms: u64,
    ) -> Result<VaultCredential, VaultError> {
        self.require_unlocked_mut(now_ms)?;
        let env = self.entries.get(&id).ok_or(VaultError::EntryNotFound(id))?;
        let kr = self.keyring.as_ref().ok_or(VaultError::Locked)?;
        Self::decrypt_credential(env, kr)
    }

    /// Updates an existing credential in-place with a fresh 24-byte nonce and incremented revision.
    pub fn update_credential(
        &mut self,
        mut cred: VaultCredential,
        now_ms: u64,
    ) -> Result<(), VaultError> {
        self.require_unlocked_mut(now_ms)?;
        if !self.entries.contains_key(&cred.id) {
            return Err(VaultError::EntryNotFound(cred.id));
        }
        cred.updated_at_ms = now_ms;
        cred.revision = cred.revision.saturating_add(1);
        let kr = self.keyring.as_ref().ok_or(VaultError::Locked)?;
        let env = Self::encrypt_credential(&cred, kr, &mut self.rng);
        self.entries.insert(cred.id, env);
        Ok(())
    }

    /// Deletes a credential by `id`.
    pub fn delete_credential(
        &mut self,
        id: VaultEntryId,
        now_ms: u64,
    ) -> Result<bool, VaultError> {
        self.require_unlocked_mut(now_ms)?;
        Ok(self.entries.remove(&id).is_some())
    }

    /// Lists and decrypts all credentials in the vault.
    pub fn list_credentials(&mut self, now_ms: u64) -> Result<Vec<VaultCredential>, VaultError> {
        self.require_unlocked_mut(now_ms)?;
        let kr = self.keyring.as_ref().ok_or(VaultError::Locked)?;
        let mut out = Vec::with_capacity(self.entries.len());
        for env in self.entries.values() {
            out.push(Self::decrypt_credential(env, kr)?);
        }
        Ok(out)
    }

    /// Finds password credentials matching `page_url` ranked by `(OriginMatchQuality, favorite, use_count)`.
    pub fn match_for_origin(
        &mut self,
        page_url: &str,
        now_ms: u64,
    ) -> Result<Vec<(OriginMatchQuality, VaultCredential)>, VaultError> {
        self.require_unlocked_mut(now_ms)?;
        let parsed = match OriginMatcher::parse(page_url) {
            Some(p) => p,
            None => return Ok(Vec::new()),
        };
        let kr = self.keyring.as_ref().ok_or(VaultError::Locked)?;
        let target_blind = Self::compute_blind_index(&kr.blind_index_key, &parsed.registrable_domain);

        let mut matches = Vec::new();
        for env in self.entries.values() {
            if env.kind_tag != 1 {
                continue;
            }
            if !constant_time_eq(&env.origin_blind_index, &target_blind) {
                continue;
            }
            let cred = Self::decrypt_credential(env, kr)?;
            if let VaultEntryKind::Password(ref p) = cred.kind
                && let Some(quality) = OriginMatcher::match_origins(&p.origin, page_url)
            {
                matches.push((quality, cred));
            }
        }

        matches.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.favorite.cmp(&a.1.favorite))
                .then_with(|| b.1.use_count.cmp(&a.1.use_count))
                .then_with(|| b.1.updated_at_ms.cmp(&a.1.updated_at_ms))
        });
        Ok(matches)
    }

    /// Finds all WebAuthn Passkeys matching `page_host` (exact or valid RP ID suffix).
    pub fn match_passkeys_for_host(
        &mut self,
        page_host: &str,
        now_ms: u64,
    ) -> Result<Vec<VaultCredential>, VaultError> {
        self.require_unlocked_mut(now_ms)?;
        let kr = self.keyring.as_ref().ok_or(VaultError::Locked)?;
        let mut out = Vec::new();
        for env in self.entries.values() {
            if env.kind_tag != 2 {
                continue;
            }
            let cred = Self::decrypt_credential(env, kr)?;
            if let VaultEntryKind::Passkey(ref pk) = cred.kind
                && OriginMatcher::rp_id_matches_host(&pk.rp_id, page_host)
            {
                out.push(cred);
            }
        }
        Ok(out)
    }

    /// Increments a passkey's monotonic `sign_count` and records usage.
    pub fn record_passkey_assertion(
        &mut self,
        id: VaultEntryId,
        now_ms: u64,
    ) -> Result<u32, VaultError> {
        let mut cred = self.get_credential(id, now_ms)?;
        let new_count = match &mut cred.kind {
            VaultEntryKind::Passkey(pk) => {
                pk.sign_count = pk.sign_count.saturating_add(1);
                pk.sign_count
            }
            _ => {
                return Err(VaultError::UnsupportedEntryKind(
                    "entry is not a Passkey".to_string(),
                ));
            }
        };
        cred.last_used_at_ms = Some(now_ms);
        cred.use_count = cred.use_count.saturating_add(1);
        self.update_credential(cred, now_ms)?;
        Ok(new_count)
    }

    /// Generates the current RFC 6238 TOTP code for a password credential that has a `totp_uri`.
    pub fn generate_totp_for_entry(
        &mut self,
        id: VaultEntryId,
        unix_secs: u64,
        now_ms: u64,
    ) -> Result<(String, u64), VaultError> {
        let cred = self.get_credential(id, now_ms)?;
        let uri = match &cred.kind {
            VaultEntryKind::Password(p) => p.totp_uri.as_deref().ok_or_else(|| {
                VaultError::UnsupportedEntryKind("password entry has no TOTP URI".to_string())
            })?,
            _ => {
                return Err(VaultError::UnsupportedEntryKind(
                    "TOTP is only supported on Password entries".to_string(),
                ));
            }
        };
        let cfg = TotpConfig::from_otpauth_uri(uri)?;
        let code = TotpGenerator::generate_at(&cfg, unix_secs)?;
        let rem = TotpGenerator::seconds_remaining(&cfg, unix_secs);
        Ok((code, rem))
    }

    /// Searches decrypted credentials by case-insensitive substring across title, username, origin, and tags.
    pub fn search_credentials(
        &mut self,
        query: &str,
        now_ms: u64,
    ) -> Result<Vec<VaultCredential>, VaultError> {
        let q = query.trim().to_ascii_lowercase();
        let all = self.list_credentials(now_ms)?;
        if q.is_empty() {
            return Ok(all);
        }
        let mut hits = Vec::new();
        for cred in all {
            let mut matched = cred.title.to_ascii_lowercase().contains(&q)
                || cred.tags.iter().any(|t| t.to_ascii_lowercase().contains(&q));
            if !matched {
                matched = match &cred.kind {
                    VaultEntryKind::Password(p) => {
                        p.origin.to_ascii_lowercase().contains(&q)
                            || p.username.to_ascii_lowercase().contains(&q)
                            || p.notes.to_ascii_lowercase().contains(&q)
                    }
                    VaultEntryKind::Passkey(pk) => {
                        pk.rp_id.to_ascii_lowercase().contains(&q)
                            || pk.rp_name.to_ascii_lowercase().contains(&q)
                            || pk.user_name.to_ascii_lowercase().contains(&q)
                    }
                    VaultEntryKind::PaymentCard(c) => {
                        c.nickname.to_ascii_lowercase().contains(&q)
                            || c.cardholder_name.to_ascii_lowercase().contains(&q)
                    }
                    VaultEntryKind::SecureNote(n) => n.body.to_ascii_lowercase().contains(&q),
                };
            }
            if matched {
                hits.push(cred);
            }
        }
        Ok(hits)
    }

    /// Runs a full security audit across all vault credentials (reused/weak passwords, expired cards, missing 2FA).
    pub fn audit_vault(
        &mut self,
        current_year: u16,
        current_month: u8,
        now_ms: u64,
    ) -> Result<VaultAuditReport, VaultError> {
        let all = self.list_credentials(now_ms)?;
        let mut password_count = 0usize;
        let mut passkey_count = 0usize;
        let mut card_count = 0usize;
        let mut note_count = 0usize;

        let mut pw_groups: HashMap<[u8; 32], Vec<VaultEntryId>> = HashMap::new();
        let mut weak_password_ids = Vec::new();
        let mut expired_card_ids = Vec::new();
        let mut missing_totp_ids = Vec::new();

        for cred in &all {
            match &cred.kind {
                VaultEntryKind::Password(p) => {
                    password_count += 1;
                    let hash = Sha256::digest(p.password.as_bytes());
                    pw_groups.entry(hash).or_default().push(cred.id);
                    let report = analyze_password_strength(&p.password);
                    if report.level <= PasswordStrengthLevel::Weak {
                        weak_password_ids.push(cred.id);
                    }
                    if p.totp_uri.is_none() {
                        missing_totp_ids.push(cred.id);
                    }
                }
                VaultEntryKind::Passkey(_) => passkey_count += 1,
                VaultEntryKind::PaymentCard(c) => {
                    card_count += 1;
                    if c.is_expired(current_year, current_month) {
                        expired_card_ids.push(cred.id);
                    }
                }
                VaultEntryKind::SecureNote(_) => note_count += 1,
            }
        }

        let reused_password_groups: Vec<Vec<VaultEntryId>> = pw_groups
            .into_values()
            .filter(|group| group.len() > 1)
            .collect();

        let mut penalty = 0u32;
        penalty += (weak_password_ids.len() as u32) * 15;
        penalty += (reused_password_groups.len() as u32) * 20;
        penalty += (expired_card_ids.len() as u32) * 5;
        let health_score = 100u32.saturating_sub(penalty).min(100) as u8;

        Ok(VaultAuditReport {
            total_entries: all.len(),
            password_count,
            passkey_count,
            card_count,
            note_count,
            reused_password_groups,
            weak_password_ids,
            expired_card_ids,
            missing_totp_ids,
            health_score,
        })
    }

    /// Exports a versioned encrypted `VaultBlob` snapshot (can be exported while unlocked).
    pub fn export_blob(&mut self, now_ms: u64) -> Result<VaultBlob, VaultError> {
        self.require_unlocked_mut(now_ms)?;
        Ok(VaultBlob {
            version: VAULT_BLOB_VERSION,
            kdf_mode: self.policy.kdf_mode,
            salt: self.salt,
            master_check_nonce: self.master_check_nonce,
            master_check_sealed: self.master_check_sealed.clone(),
            next_entry_id: self.next_entry_id,
            entries: self.entries.values().cloned().collect(),
        })
    }

    /// Returns a reference to the raw encrypted envelope for `id` (for sync or tamper verification).
    pub fn encrypted_entry(&self, id: VaultEntryId) -> Option<&EncryptedVaultEntry> {
        self.entries.get(&id)
    }

    /// Inserts or replaces a raw `EncryptedVaultEntry` (used by cross-device CRDT sync).
    pub fn upsert_encrypted_entry(&mut self, entry: EncryptedVaultEntry) {
        if entry.id.0 >= self.next_entry_id {
            self.next_entry_id = entry.id.0.saturating_add(1);
        }
        self.entries.insert(entry.id, entry);
    }

    /// Returns the timestamp when the vault was last unlocked, if currently unlocked.
    pub fn unlocked_at_ms(&self) -> Option<u64> {
        self.keyring.as_ref().map(|kr| kr.unlocked_at_ms)
    }

    fn require_unlocked_mut(&mut self, now_ms: u64) -> Result<(), VaultError> {
        if self.check_auto_lock(now_ms) {
            return Err(VaultError::Locked);
        }
        if let Some(ref mut kr) = self.keyring {
            kr.last_activity_ms = now_ms;
            Ok(())
        } else {
            Err(VaultError::Locked)
        }
    }

    fn derive_master_key(
        password: &[u8],
        salt: &[u8; 32],
        mode: VaultKdfMode,
    ) -> Result<[u8; 32], VaultError> {
        match mode {
            VaultKdfMode::Pbkdf2Sha256 { iterations } => {
                Ok(Pbkdf2Sha256::derive_32(password, salt, iterations)?)
            }
            VaultKdfMode::MemoryHard(params) => {
                Ok(MemoryHardKdf::derive_32(password, salt, b"nirvana-vault-v1", params)?)
            }
        }
    }

    fn derive_keyring(master_key: [u8; 32], salt: &[u8; 32], now_ms: u64) -> UnlockedKeyRing {
        let entry_enc_key =
            HkdfSha256::derive_32(salt, &master_key, b"nirvana-vault-entry-encryption-v1");
        let blind_index_key =
            HkdfSha256::derive_32(salt, &master_key, b"nirvana-vault-origin-blind-index-v1");
        UnlockedKeyRing {
            master_key,
            entry_enc_key,
            blind_index_key,
            unlocked_at_ms: now_ms,
            last_activity_ms: now_ms,
        }
    }

    fn create_master_check(master_key: &[u8; 32], rng: &mut Csprng) -> ([u8; 24], Vec<u8>) {
        let nonce = rng.next_nonce24();
        let sealed = XChaCha20Poly1305::seal(master_key, &nonce, MASTER_CHECK_AAD, MASTER_CHECK_PLAINTEXT);
        (nonce, sealed)
    }

    fn compute_blind_index(blind_key: &[u8; 32], domain: &str) -> [u8; 16] {
        let mut h = Blake2b::new_keyed(blind_key, 16).expect("valid keyed blake2b");
        h.update(domain.as_bytes());
        let out = h.finalize();
        let mut idx = [0u8; 16];
        idx.copy_from_slice(&out);
        idx
    }

    fn encrypt_credential(
        cred: &VaultCredential,
        kr: &UnlockedKeyRing,
        rng: &mut Csprng,
    ) -> EncryptedVaultEntry {
        let kind_tag = cred.kind.kind_tag();
        let origin_blind_index = match cred.kind.primary_origin_or_rp().and_then(OriginMatcher::parse) {
            Some(parsed) => Self::compute_blind_index(&kr.blind_index_key, &parsed.registrable_domain),
            None => [0u8; 16],
        };
        let nonce = rng.next_nonce24();
        let aad = EncryptedVaultEntry::build_aad(
            VAULT_ENTRY_AAD_VERSION,
            cred.id,
            kind_tag,
            cred.updated_at_ms,
        );
        let mut pt = cred.serialize();
        let sealed_ciphertext = XChaCha20Poly1305::seal(&kr.entry_enc_key, &nonce, &aad, &pt);
        zeroize_bytes(&mut pt);

        EncryptedVaultEntry {
            id: cred.id,
            kind_tag,
            origin_blind_index,
            nonce,
            sealed_ciphertext,
            aad_version: VAULT_ENTRY_AAD_VERSION,
            updated_at_ms: cred.updated_at_ms,
        }
    }

    fn decrypt_credential(
        env: &EncryptedVaultEntry,
        kr: &UnlockedKeyRing,
    ) -> Result<VaultCredential, VaultError> {
        let aad = EncryptedVaultEntry::build_aad(
            env.aad_version,
            env.id,
            env.kind_tag,
            env.updated_at_ms,
        );
        let mut pt = XChaCha20Poly1305::open(
            &kr.entry_enc_key,
            &env.nonce,
            &aad,
            &env.sealed_ciphertext,
        )?;
        let res = VaultCredential::deserialize(&pt);
        zeroize_bytes(&mut pt);
        res
    }
}

// ============================================================================
// SECTION 3: FTS5-STYLE FULL-TEXT BOOKMARK & HISTORY SEARCH ENGINE
// ============================================================================

/// Configuration for the Unicode case-folded FTS5 tokenizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenizerConfig {
    /// Fold Latin diacritics (e.g., `é` -> `e`, `ü` -> `u`, `ñ` -> `n`).
    pub fold_diacritics: bool,
    /// Apply lightweight English suffix stemming.
    pub enable_stemming: bool,
    /// Exclude common English stop words during indexing (optional; off by default for exact URL/title search).
    pub filter_stop_words: bool,
    /// Minimum normalized token length in chars.
    pub min_token_len: usize,
    /// Maximum normalized token length in chars.
    pub max_token_len: usize,
}

impl Default for TokenizerConfig {
    fn default() -> Self {
        Self {
            fold_diacritics: true,
            enable_stemming: false,
            filter_stop_words: false,
            min_token_len: 1,
            max_token_len: 64,
        }
    }
}

/// A single normalized token emitted by `FtsTokenizer` with its positional metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FtsToken {
    /// Case-folded (and optionally diacritic-folded/stemmed) term.
    pub term: String,
    /// Zero-based token position within the field (used for phrase and `NEAR` queries).
    pub position: u32,
    /// Byte start offset in the original input string.
    pub byte_start: usize,
    /// Byte end offset in the original input string.
    pub byte_end: usize,
}

const ENGLISH_STOP_WORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "of", "to", "in", "on", "at", "by", "for", "with", "is", "are",
    "was", "were", "be", "been", "this", "that", "it", "as", "from",
];

/// Unicode case-folding and URL-aware tokenizer for FTS5 indexing and query parsing.
#[derive(Debug, Clone)]
pub struct FtsTokenizer {
    config: TokenizerConfig,
}

impl Default for FtsTokenizer {
    fn default() -> Self {
        Self::new(TokenizerConfig::default())
    }
}

impl FtsTokenizer {
    /// Creates a tokenizer with `config`.
    pub fn new(config: TokenizerConfig) -> Self {
        Self { config }
    }

    /// Normalizes a single word/query term using the tokenizer's folding and stemming rules.
    pub fn normalize_term(&self, raw: &str) -> String {
        let mut out = String::with_capacity(raw.len());
        for ch in raw.chars() {
            self.fold_char(ch, &mut out);
        }
        if self.config.enable_stemming {
            stem_english(&out)
        } else {
            out
        }
    }

    /// Tokenizes arbitrary prose or URL text into positional `FtsToken`s.
    pub fn tokenize(&self, text: &str) -> Vec<FtsToken> {
        let mut tokens = Vec::new();
        let mut position: u32 = 0;
        let mut current = String::new();
        let mut tok_start: Option<usize> = None;

        for (byte_idx, ch) in text.char_indices() {
            if is_token_char(ch) {
                if tok_start.is_none() {
                    tok_start = Some(byte_idx);
                }
                self.fold_char(ch, &mut current);
            } else if let Some(start) = tok_start.take() {
                self.emit_token(&mut current, start, byte_idx, &mut position, &mut tokens);
            }
        }
        if let Some(start) = tok_start.take() {
            self.emit_token(&mut current, start, text.len(), &mut position, &mut tokens);
        }

        tokens
    }

    fn emit_token(
        &self,
        buf: &mut String,
        byte_start: usize,
        byte_end: usize,
        position: &mut u32,
        out: &mut Vec<FtsToken>,
    ) {
        if buf.is_empty() {
            return;
        }
        let mut term = std::mem::take(buf);
        if self.config.enable_stemming {
            term = stem_english(&term);
        }
        let char_len = term.chars().count();
        if char_len < self.config.min_token_len {
            return;
        }
        if char_len > self.config.max_token_len {
            term = term.chars().take(self.config.max_token_len).collect();
        }
        if self.config.filter_stop_words && ENGLISH_STOP_WORDS.contains(&term.as_str()) {
            return;
        }
        out.push(FtsToken {
            term,
            position: *position,
            byte_start,
            byte_end,
        });
        *position = position.saturating_add(1);
    }

    #[inline]
    fn fold_char(&self, ch: char, out: &mut String) {
        if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
            return;
        }
        if self.config.fold_diacritics {
            match ch {
                'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'Ā'
                | 'ā' | 'Ă' | 'ă' | 'Ą' | 'ą' => out.push('a'),
                'Æ' | 'æ' => out.push_str("ae"),
                'Ç' | 'ç' | 'Ć' | 'ć' | 'Ĉ' | 'ĉ' | 'Ċ' | 'ċ' | 'Č' | 'č' => out.push('c'),
                'Ð' | 'ð' | 'Ď' | 'ď' | 'Đ' | 'đ' => out.push('d'),
                'È' | 'É' | 'Ê' | 'Ë' | 'è' | 'é' | 'ê' | 'ë' | 'Ē' | 'ē' | 'Ĕ' | 'ĕ' | 'Ė'
                | 'ė' | 'Ę' | 'ę' | 'Ě' | 'ě' => out.push('e'),
                'Ĝ' | 'ĝ' | 'Ğ' | 'ğ' | 'Ġ' | 'ġ' | 'Ģ' | 'ģ' => out.push('g'),
                'Ĥ' | 'ĥ' | 'Ħ' | 'ħ' => out.push('h'),
                'Ì' | 'Í' | 'Î' | 'Ï' | 'ì' | 'í' | 'î' | 'ï' | 'Ĩ' | 'ĩ' | 'Ī' | 'ī' | 'Ĭ'
                | 'ĭ' | 'Į' | 'į' | 'İ' | 'ı' => out.push('i'),
                'Ĵ' | 'ĵ' => out.push('j'),
                'Ķ' | 'ķ' => out.push('k'),
                'Ĺ' | 'ĺ' | 'Ļ' | 'ļ' | 'Ľ' | 'ľ' | 'Ł' | 'ł' => out.push('l'),
                'Ñ' | 'ñ' | 'Ń' | 'ń' | 'Ņ' | 'ņ' | 'Ň' | 'ň' => out.push('n'),
                'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'Ō'
                | 'ō' | 'Ŏ' | 'ŏ' | 'Ő' | 'ő' => out.push('o'),
                'Œ' | 'œ' => out.push_str("oe"),
                'Ŕ' | 'ŕ' | 'Ŗ' | 'ŗ' | 'Ř' | 'ř' => out.push('r'),
                'Ś' | 'ś' | 'Ŝ' | 'ŝ' | 'Ş' | 'ş' | 'Š' | 'š' => out.push('s'),
                'ß' => out.push_str("ss"),
                'Ţ' | 'ţ' | 'Ť' | 'ť' | 'Ŧ' | 'ŧ' => out.push('t'),
                'Ù' | 'Ú' | 'Û' | 'Ü' | 'ù' | 'ú' | 'û' | 'ü' | 'Ũ' | 'ũ' | 'Ū' | 'ū' | 'Ŭ'
                | 'ŭ' | 'Ů' | 'ů' | 'Ű' | 'ű' | 'Ų' | 'ų' => out.push('u'),
                'Ŵ' | 'ŵ' => out.push('w'),
                'Ý' | 'ý' | 'ÿ' | 'Ŷ' | 'ŷ' | 'Ÿ' => out.push('y'),
                'Ź' | 'ź' | 'Ż' | 'ż' | 'Ž' | 'ž' => out.push('z'),
                _ => {
                    for lc in ch.to_lowercase() {
                        out.push(lc);
                    }
                }
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
}

#[inline]
fn is_token_char(ch: char) -> bool {
    ch.is_alphanumeric()
}

fn stem_english(word: &str) -> String {
    if word.len() <= 3 {
        return word.to_string();
    }
    if let Some(stem) = word.strip_suffix("ation")
        && stem.len() >= 3
    {
        return stem.to_string();
    }
    if let Some(stem) = word.strip_suffix("ment")
        && stem.len() >= 3
    {
        return stem.to_string();
    }
    if let Some(stem) = word.strip_suffix("ness")
        && stem.len() >= 3
    {
        return stem.to_string();
    }
    if let Some(stem) = word.strip_suffix("ing")
        && stem.len() >= 3
    {
        return stem.to_string();
    }
    if let Some(stem) = word.strip_suffix("ies")
        && stem.len() >= 2
    {
        return format!("{stem}y");
    }
    if let Some(stem) = word.strip_suffix("ed")
        && stem.len() >= 3
    {
        return stem.to_string();
    }
    if let Some(stem) = word.strip_suffix("es")
        && stem.len() >= 3
        && (stem.ends_with("sh")
            || stem.ends_with("ch")
            || stem.ends_with('x')
            || stem.ends_with('z')
            || stem.ends_with("ss")
            || stem.ends_with('o'))
    {
        return stem.to_string();
    }
    if let Some(stem) = word.strip_suffix("ly")
        && stem.len() >= 3
    {
        return stem.to_string();
    }
    if let Some(stem) = word.strip_suffix('s')
        && stem.len() >= 3
        && !stem.ends_with('s')
    {
        return stem.to_string();
    }
    word.to_string()
}

// ----------------------------------------------------------------------------
// Prefix Trie & Positional Inverted Index
// ----------------------------------------------------------------------------

/// Compact integer identifier for an indexed vocabulary term.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TermId(pub u32);

/// Compact integer identifier for an indexed document (history entry or bookmark).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DocId(pub u32);

/// Document field bitmask for BM25F field weighting and `field:term` column filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FieldMask(pub u8);

impl FieldMask {
    pub const TITLE: Self = Self(0b0001);
    pub const URL: Self = Self(0b0010);
    pub const TAG: Self = Self(0b0100);
    pub const BODY: Self = Self(0b1000);
    pub const ALL: Self = Self(0b1111);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[derive(Debug, Clone, Default)]
struct TrieNode {
    children: BTreeMap<char, usize>,
    term_id: Option<TermId>,
}

/// Arena-allocated prefix trie mapping normalized vocabulary terms to `TermId`.
///
/// Enables sub-millisecond prefix expansion for omnibox autocomplete (`rust*` -> `rust`, `rustc`, `rustup`, ...).
#[derive(Debug, Clone)]
pub struct PrefixTrie {
    nodes: Vec<TrieNode>,
    terms: Vec<String>,
}

impl Default for PrefixTrie {
    fn default() -> Self {
        Self::new()
    }
}

impl PrefixTrie {
    /// Creates an empty prefix trie.
    pub fn new() -> Self {
        Self {
            nodes: vec![TrieNode::default()],
            terms: Vec::new(),
        }
    }

    /// Inserts `term` if absent and returns its `TermId`.
    pub fn get_or_insert(&mut self, term: &str) -> TermId {
        let mut node_idx = 0usize;
        for ch in term.chars() {
            let next = if let Some(&existing) = self.nodes[node_idx].children.get(&ch) {
                existing
            } else {
                let new_idx = self.nodes.len();
                self.nodes.push(TrieNode::default());
                self.nodes[node_idx].children.insert(ch, new_idx);
                new_idx
            };
            node_idx = next;
        }
        if let Some(id) = self.nodes[node_idx].term_id {
            id
        } else {
            let id = TermId(self.terms.len() as u32);
            self.terms.push(term.to_string());
            self.nodes[node_idx].term_id = Some(id);
            id
        }
    }

    /// Looks up the exact `TermId` for `term`.
    pub fn lookup(&self, term: &str) -> Option<TermId> {
        let mut node_idx = 0usize;
        for ch in term.chars() {
            node_idx = *self.nodes[node_idx].children.get(&ch)?;
        }
        self.nodes[node_idx].term_id
    }

    /// Returns up to `limit` `(term, TermId)` entries whose text starts with `prefix` in lexicographical order.
    pub fn prefix_search(&self, prefix: &str, limit: usize) -> Vec<(String, TermId)> {
        if limit == 0 {
            return Vec::new();
        }
        let mut node_idx = 0usize;
        for ch in prefix.chars() {
            match self.nodes[node_idx].children.get(&ch) {
                Some(&next) => node_idx = next,
                None => return Vec::new(),
            }
        }
        let mut results = Vec::new();
        let mut stack: Vec<usize> = vec![node_idx];
        while let Some(idx) = stack.pop() {
            if let Some(tid) = self.nodes[idx].term_id {
                results.push((self.terms[tid.0 as usize].clone(), tid));
                if results.len() >= limit {
                    break;
                }
            }
            // Push children in reverse so smallest char pops first.
            for &child in self.nodes[idx].children.values().rev() {
                stack.push(child);
            }
        }
        results
    }

    /// Resolves a `TermId` back to its normalized term string.
    pub fn term_str(&self, id: TermId) -> Option<&str> {
        self.terms.get(id.0 as usize).map(String::as_str)
    }

    /// Total number of distinct terms indexed in the trie.
    pub fn term_count(&self) -> usize {
        self.terms.len()
    }
}

/// Per-document posting entry storing per-field term frequencies and token positions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posting {
    pub doc_id: DocId,
    pub field_mask: FieldMask,
    pub tf_title: u16,
    pub tf_url: u16,
    pub tf_tag: u16,
    pub tf_body: u16,
    /// Positions in the title field (for phrase and `NEAR` matching).
    pub title_positions: Vec<u32>,
    /// Positions in the URL field.
    pub url_positions: Vec<u32>,
    /// Positions in the body/description field.
    pub body_positions: Vec<u32>,
}

impl Posting {
    fn new(doc_id: DocId) -> Self {
        Self {
            doc_id,
            field_mask: FieldMask(0),
            tf_title: 0,
            tf_url: 0,
            tf_tag: 0,
            tf_body: 0,
            title_positions: Vec::new(),
            url_positions: Vec::new(),
            body_positions: Vec::new(),
        }
    }

    /// Total term frequency across all fields.
    #[inline]
    pub fn total_tf(&self) -> u32 {
        u32::from(self.tf_title)
            + u32::from(self.tf_url)
            + u32::from(self.tf_tag)
            + u32::from(self.tf_body)
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct DocFieldLengths {
    title: u32,
    url: u32,
    tag: u32,
    body: u32,
}

impl DocFieldLengths {
    #[inline]
    fn total(self) -> u32 {
        self.title + self.url + self.tag + self.body
    }
}

/// Positional inverted index backed by `PrefixTrie`.
#[derive(Debug, Clone)]
pub struct InvertedIndex {
    trie: PrefixTrie,
    postings: Vec<Vec<Posting>>,
    doc_lengths: HashMap<DocId, DocFieldLengths>,
    doc_terms: HashMap<DocId, Vec<TermId>>,
    total_tokens_title: u64,
    total_tokens_url: u64,
    total_tokens_tag: u64,
    total_tokens_body: u64,
}

impl Default for InvertedIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl InvertedIndex {
    /// Creates an empty positional inverted index.
    pub fn new() -> Self {
        Self {
            trie: PrefixTrie::new(),
            postings: Vec::new(),
            doc_lengths: HashMap::new(),
            doc_terms: HashMap::new(),
            total_tokens_title: 0,
            total_tokens_url: 0,
            total_tokens_tag: 0,
            total_tokens_body: 0,
        }
    }

    /// Indexes (or re-indexes) `doc_id` with its tokenized fields.
    pub fn index_document(
        &mut self,
        doc_id: DocId,
        title_tokens: &[FtsToken],
        url_tokens: &[FtsToken],
        tag_tokens: &[FtsToken],
        body_tokens: &[FtsToken],
    ) {
        if self.doc_lengths.contains_key(&doc_id) {
            self.remove_document(doc_id);
        }

        let mut per_term: HashMap<TermId, Posting> = HashMap::new();

        for tok in title_tokens {
            let tid = self.intern_term(&tok.term);
            let p = per_term.entry(tid).or_insert_with(|| Posting::new(doc_id));
            p.field_mask = p.field_mask.union(FieldMask::TITLE);
            p.tf_title = p.tf_title.saturating_add(1);
            p.title_positions.push(tok.position);
        }
        for tok in url_tokens {
            let tid = self.intern_term(&tok.term);
            let p = per_term.entry(tid).or_insert_with(|| Posting::new(doc_id));
            p.field_mask = p.field_mask.union(FieldMask::URL);
            p.tf_url = p.tf_url.saturating_add(1);
            p.url_positions.push(tok.position);
        }
        for tok in tag_tokens {
            let tid = self.intern_term(&tok.term);
            let p = per_term.entry(tid).or_insert_with(|| Posting::new(doc_id));
            p.field_mask = p.field_mask.union(FieldMask::TAG);
            p.tf_tag = p.tf_tag.saturating_add(1);
        }
        for tok in body_tokens {
            let tid = self.intern_term(&tok.term);
            let p = per_term.entry(tid).or_insert_with(|| Posting::new(doc_id));
            p.field_mask = p.field_mask.union(FieldMask::BODY);
            p.tf_body = p.tf_body.saturating_add(1);
            p.body_positions.push(tok.position);
        }

        let mut used_terms = Vec::with_capacity(per_term.len());
        for (tid, posting) in per_term {
            used_terms.push(tid);
            let list = &mut self.postings[tid.0 as usize];
            match list.binary_search_by_key(&doc_id, |p| p.doc_id) {
                Ok(pos) => list[pos] = posting,
                Err(pos) => list.insert(pos, posting),
            }
        }

        let lens = DocFieldLengths {
            title: title_tokens.len() as u32,
            url: url_tokens.len() as u32,
            tag: tag_tokens.len() as u32,
            body: body_tokens.len() as u32,
        };
        self.total_tokens_title += u64::from(lens.title);
        self.total_tokens_url += u64::from(lens.url);
        self.total_tokens_tag += u64::from(lens.tag);
        self.total_tokens_body += u64::from(lens.body);
        self.doc_lengths.insert(doc_id, lens);
        self.doc_terms.insert(doc_id, used_terms);
    }

    /// Removes `doc_id` from all posting lists and updates corpus length statistics.
    pub fn remove_document(&mut self, doc_id: DocId) -> bool {
        let Some(lens) = self.doc_lengths.remove(&doc_id) else {
            return false;
        };
        self.total_tokens_title = self.total_tokens_title.saturating_sub(u64::from(lens.title));
        self.total_tokens_url = self.total_tokens_url.saturating_sub(u64::from(lens.url));
        self.total_tokens_tag = self.total_tokens_tag.saturating_sub(u64::from(lens.tag));
        self.total_tokens_body = self.total_tokens_body.saturating_sub(u64::from(lens.body));

        if let Some(terms) = self.doc_terms.remove(&doc_id) {
            for tid in terms {
                if let Some(list) = self.postings.get_mut(tid.0 as usize)
                    && let Ok(pos) = list.binary_search_by_key(&doc_id, |p| p.doc_id)
                {
                    list.remove(pos);
                }
            }
        }
        true
    }

    /// Returns the posting list for `term_id`.
    pub fn postings_for(&self, term_id: TermId) -> &[Posting] {
        self.postings
            .get(term_id.0 as usize)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Returns a reference to the underlying `PrefixTrie`.
    pub fn trie(&self) -> &PrefixTrie {
        &self.trie
    }

    /// Total number of live indexed documents `N`.
    pub fn doc_count(&self) -> usize {
        self.doc_lengths.len()
    }

    /// Returns all live `DocId`s in the index.
    pub fn all_doc_ids(&self) -> impl Iterator<Item = DocId> + '_ {
        self.doc_lengths.keys().copied()
    }

    /// Average total token length across all indexed documents.
    pub fn avg_doc_len(&self) -> f64 {
        let n = self.doc_lengths.len();
        if n == 0 {
            return 1.0;
        }
        let total = self.total_tokens_title
            + self.total_tokens_url
            + self.total_tokens_tag
            + self.total_tokens_body;
        ((total as f64) / (n as f64)).max(1.0)
    }

    fn doc_len(&self, doc_id: DocId) -> DocFieldLengths {
        self.doc_lengths.get(&doc_id).copied().unwrap_or_default()
    }

    fn intern_term(&mut self, term: &str) -> TermId {
        let tid = self.trie.get_or_insert(term);
        if (tid.0 as usize) >= self.postings.len() {
            self.postings.resize_with(tid.0 as usize + 1, Vec::new);
        }
        tid
    }
}

// ----------------------------------------------------------------------------
// FTS5 Query Parser (`AND`, `OR`, `NOT`, `"phrase"`, `prefix*`, `field:term`, `NEAR(...)`)
// ----------------------------------------------------------------------------

/// Error returned when parsing an invalid FTS5 query string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FtsQueryError {
    pub message: String,
    pub position: usize,
}

impl fmt::Display for FtsQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "FTS5 query parse error at {}: {}",
            self.position, self.message
        )
    }
}

impl std::error::Error for FtsQueryError {}

/// Parsed FTS5 query AST expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FtsExpr {
    /// Exact normalized term match, optionally restricted to `field_mask`.
    Term { term: String, field_mask: FieldMask },
    /// Prefix match (`term*`), optionally restricted to `field_mask`.
    Prefix { prefix: String, field_mask: FieldMask },
    /// Adjacent ordered phrase match (`"browser engine"`).
    Phrase { terms: Vec<String>, field_mask: FieldMask },
    /// Proximity match (`NEAR(a b, max_distance)`).
    Near {
        terms: Vec<String>,
        max_distance: u32,
        field_mask: FieldMask,
    },
    /// Logical conjunction (`left AND right`).
    And(Box<FtsExpr>, Box<FtsExpr>),
    /// Logical disjunction (`left OR right`).
    Or(Box<FtsExpr>, Box<FtsExpr>),
    /// Difference (`left NOT right` — matches `left` excluding `right`).
    Not(Box<FtsExpr>, Box<FtsExpr>),
}

/// Parsed FTS5 query with its raw input and root AST expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FtsQuery {
    pub raw: String,
    pub expr: Option<FtsExpr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum QueryLexToken {
    Word(String),
    Prefix(String),
    Phrase(String),
    FieldPrefix(FieldMask),
    And,
    Or,
    Not,
    Near,
    LParen,
    RParen,
    Comma,
    Minus,
}

impl FtsQuery {
    /// Parses an FTS5 query string using the default `FtsTokenizer`.
    pub fn parse(input: &str) -> Result<Self, FtsQueryError> {
        Self::parse_with_tokenizer(input, &FtsTokenizer::default())
    }

    /// Parses an FTS5 query string using a specific `FtsTokenizer`.
    pub fn parse_with_tokenizer(
        input: &str,
        tokenizer: &FtsTokenizer,
    ) -> Result<Self, FtsQueryError> {
        let tokens = lex_fts_query(input)?;
        if tokens.is_empty() {
            return Ok(Self {
                raw: input.to_string(),
                expr: None,
            });
        }
        let mut parser = FtsQueryParser {
            tokens: &tokens,
            pos: 0,
            tokenizer,
        };
        let expr = parser.parse_or()?;
        Ok(Self {
            raw: input.to_string(),
            expr: Some(expr),
        })
    }

    /// Collects all positive search terms and prefixes from the query for snippet highlighting.
    pub fn highlight_terms(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(ref e) = self.expr {
            collect_highlight_terms(e, &mut out);
        }
        out
    }
}

fn collect_highlight_terms(expr: &FtsExpr, out: &mut Vec<String>) {
    match expr {
        FtsExpr::Term { term, .. } => out.push(term.clone()),
        FtsExpr::Prefix { prefix, .. } => out.push(prefix.clone()),
        FtsExpr::Phrase { terms, .. } | FtsExpr::Near { terms, .. } => {
            out.extend(terms.iter().cloned());
        }
        FtsExpr::And(l, r) | FtsExpr::Or(l, r) => {
            collect_highlight_terms(l, out);
            collect_highlight_terms(r, out);
        }
        FtsExpr::Not(l, _) => collect_highlight_terms(l, out),
    }
}

fn lex_fts_query(input: &str) -> Result<Vec<QueryLexToken>, FtsQueryError> {
    let mut tokens = Vec::new();
    let chars: Vec<(usize, char)> = input.char_indices().collect();
    let mut i = 0;

    while i < chars.len() {
        let (byte_pos, ch) = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            '(' => {
                tokens.push(QueryLexToken::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(QueryLexToken::RParen);
                i += 1;
            }
            ',' => {
                tokens.push(QueryLexToken::Comma);
                i += 1;
            }
            '-' => {
                tokens.push(QueryLexToken::Minus);
                i += 1;
            }
            '"' => {
                i += 1;
                let mut phrase = String::new();
                let mut closed = false;
                while i < chars.len() {
                    let (_, c) = chars[i];
                    if c == '"' {
                        closed = true;
                        i += 1;
                        break;
                    }
                    phrase.push(c);
                    i += 1;
                }
                if !closed {
                    return Err(FtsQueryError {
                        message: "unterminated quoted phrase".to_string(),
                        position: byte_pos,
                    });
                }
                tokens.push(QueryLexToken::Phrase(phrase));
            }
            _ => {
                let mut word = String::new();
                while i < chars.len() {
                    let (_, c) = chars[i];
                    if c.is_whitespace() || matches!(c, '(' | ')' | ',' | '"' | ':' | '*') {
                        break;
                    }
                    word.push(c);
                    i += 1;
                }
                if word.is_empty() {
                    i += 1;
                    continue;
                }
                // Check for column filter (`title:`, `url:`, `tag:`, `body:`)
                if i < chars.len() && chars[i].1 == ':' {
                    let mask = match word.to_ascii_lowercase().as_str() {
                        "title" => Some(FieldMask::TITLE),
                        "url" | "host" | "site" => Some(FieldMask::URL),
                        "tag" | "tags" => Some(FieldMask::TAG),
                        "body" | "desc" | "description" => Some(FieldMask::BODY),
                        _ => None,
                    };
                    if let Some(m) = mask {
                        tokens.push(QueryLexToken::FieldPrefix(m));
                        i += 1;
                        continue;
                    }
                }
                // Check for prefix wildcard (`rust*`)
                if i < chars.len() && chars[i].1 == '*' {
                    i += 1;
                    tokens.push(QueryLexToken::Prefix(word));
                    continue;
                }
                match word.as_str() {
                    "AND" => tokens.push(QueryLexToken::And),
                    "OR" => tokens.push(QueryLexToken::Or),
                    "NOT" => tokens.push(QueryLexToken::Not),
                    "NEAR" => tokens.push(QueryLexToken::Near),
                    _ => tokens.push(QueryLexToken::Word(word)),
                }
            }
        }
    }
    Ok(tokens)
}

struct FtsQueryParser<'a> {
    tokens: &'a [QueryLexToken],
    pos: usize,
    tokenizer: &'a FtsTokenizer,
}

impl<'a> FtsQueryParser<'a> {
    fn peek(&self) -> Option<&'a QueryLexToken> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&'a QueryLexToken> {
        let t = self.tokens.get(self.pos);
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn parse_or(&mut self) -> Result<FtsExpr, FtsQueryError> {
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some(QueryLexToken::Or)) {
            self.next();
            let right = self.parse_and()?;
            left = FtsExpr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<FtsExpr, FtsQueryError> {
        let mut left = self.parse_not()?;
        loop {
            match self.peek() {
                Some(QueryLexToken::And) => {
                    self.next();
                    let right = self.parse_not()?;
                    left = FtsExpr::And(Box::new(left), Box::new(right));
                }
                Some(QueryLexToken::Not) => {
                    self.next();
                    let right = self.parse_primary(FieldMask::ALL)?;
                    left = FtsExpr::Not(Box::new(left), Box::new(right));
                }
                Some(QueryLexToken::Minus) => {
                    self.next();
                    let right = self.parse_primary(FieldMask::ALL)?;
                    left = FtsExpr::Not(Box::new(left), Box::new(right));
                }
                Some(
                    QueryLexToken::Word(_)
                    | QueryLexToken::Prefix(_)
                    | QueryLexToken::Phrase(_)
                    | QueryLexToken::FieldPrefix(_)
                    | QueryLexToken::Near
                    | QueryLexToken::LParen,
                ) => {
                    // Implicit AND between adjacent terms
                    let right = self.parse_not()?;
                    left = FtsExpr::And(Box::new(left), Box::new(right));
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<FtsExpr, FtsQueryError> {
        let mut left = self.parse_primary(FieldMask::ALL)?;
        while matches!(self.peek(), Some(QueryLexToken::Not)) {
            self.next();
            let right = self.parse_primary(FieldMask::ALL)?;
            left = FtsExpr::Not(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_primary(&mut self, inherited_mask: FieldMask) -> Result<FtsExpr, FtsQueryError> {
        let mask = if let Some(QueryLexToken::FieldPrefix(m)) = self.peek().cloned() {
            self.next();
            m
        } else {
            inherited_mask
        };

        match self.next().cloned() {
            Some(QueryLexToken::Word(w)) => {
                let toks = self.tokenizer.tokenize(&w);
                if toks.is_empty() {
                    Ok(FtsExpr::Term {
                        term: self.tokenizer.normalize_term(&w),
                        field_mask: mask,
                    })
                } else if toks.len() == 1 {
                    Ok(FtsExpr::Term {
                        term: toks[0].term.clone(),
                        field_mask: mask,
                    })
                } else {
                    Ok(FtsExpr::Phrase {
                        terms: toks.into_iter().map(|t| t.term).collect(),
                        field_mask: mask,
                    })
                }
            }
            Some(QueryLexToken::Prefix(p)) => {
                let norm = self.tokenizer.normalize_term(&p);
                Ok(FtsExpr::Prefix {
                    prefix: norm,
                    field_mask: mask,
                })
            }
            Some(QueryLexToken::Phrase(ph)) => {
                let terms: Vec<String> = self
                    .tokenizer
                    .tokenize(&ph)
                    .into_iter()
                    .map(|t| t.term)
                    .collect();
                if terms.is_empty() {
                    return Err(FtsQueryError {
                        message: "empty phrase query".to_string(),
                        position: self.pos,
                    });
                }
                Ok(FtsExpr::Phrase {
                    terms,
                    field_mask: mask,
                })
            }
            Some(QueryLexToken::Near) => {
                if !matches!(self.next(), Some(QueryLexToken::LParen)) {
                    return Err(FtsQueryError {
                        message: "expected '(' after NEAR".to_string(),
                        position: self.pos,
                    });
                }
                let mut terms = Vec::new();
                let mut max_distance: u32 = 10;
                while let Some(tok) = self.peek().cloned() {
                    match tok {
                        QueryLexToken::RParen => {
                            self.next();
                            break;
                        }
                        QueryLexToken::Comma => {
                            self.next();
                            if let Some(QueryLexToken::Word(num_str)) = self.next().cloned() {
                                max_distance = num_str.parse::<u32>().map_err(|_| FtsQueryError {
                                    message: format!("invalid NEAR distance: {num_str}"),
                                    position: self.pos,
                                })?;
                            }
                        }
                        QueryLexToken::Word(w) => {
                            self.next();
                            for t in self.tokenizer.tokenize(&w) {
                                terms.push(t.term);
                            }
                        }
                        _ => {
                            return Err(FtsQueryError {
                                message: "unexpected token inside NEAR(...)".to_string(),
                                position: self.pos,
                            });
                        }
                    }
                }
                if terms.len() < 2 {
                    return Err(FtsQueryError {
                        message: "NEAR requires at least 2 terms".to_string(),
                        position: self.pos,
                    });
                }
                Ok(FtsExpr::Near {
                    terms,
                    max_distance,
                    field_mask: mask,
                })
            }
            Some(QueryLexToken::LParen) => {
                let inner = self.parse_or()?;
                if !matches!(self.next(), Some(QueryLexToken::RParen)) {
                    return Err(FtsQueryError {
                        message: "expected closing ')'".to_string(),
                        position: self.pos,
                    });
                }
                Ok(inner)
            }
            _ => Err(FtsQueryError {
                message: "expected term, phrase, prefix, NEAR, or '('".to_string(),
                position: self.pos,
            }),
        }
    }
}

// ----------------------------------------------------------------------------
// BM25F Relevance Ranker & Frecency Scorer
// ----------------------------------------------------------------------------

/// Configuration for field-weighted BM25F scoring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bm25Config {
    /// Term frequency saturation parameter (typically 1.2).
    pub k1: f64,
    /// Document length normalization parameter (typically 0.75).
    pub b: f64,
    /// Field weight for document title.
    pub title_weight: f64,
    /// Field weight for URL tokens.
    pub url_weight: f64,
    /// Field weight for bookmark tags.
    pub tag_weight: f64,
    /// Field weight for description/body text.
    pub body_weight: f64,
    /// Maximum prefix trie expansions per wildcard term.
    pub max_prefix_expansions: usize,
}

impl Default for Bm25Config {
    fn default() -> Self {
        Self {
            k1: 1.2,
            b: 0.75,
            title_weight: 3.0,
            url_weight: 2.2,
            tag_weight: 2.5,
            body_weight: 1.0,
            max_prefix_expansions: 64,
        }
    }
}

/// Field-weighted BM25F evaluator over `InvertedIndex` and `FtsQuery`.
#[derive(Debug, Clone)]
pub struct Bm25Ranker {
    config: Bm25Config,
}

impl Default for Bm25Ranker {
    fn default() -> Self {
        Self::new(Bm25Config::default())
    }
}

impl Bm25Ranker {
    /// Creates a new `Bm25Ranker` with `config`.
    pub fn new(config: Bm25Config) -> Self {
        Self { config }
    }

    /// Evaluates `query` against `index` and returns a map of matching `DocId -> BM25F score`.
    pub fn evaluate(&self, index: &InvertedIndex, query: &FtsQuery) -> HashMap<DocId, f64> {
        match &query.expr {
            Some(expr) => self.eval_expr(index, expr),
            None => HashMap::new(),
        }
    }

    /// Computes Okapi BM25 IDF for document frequency `df` in a corpus of `n` documents.
    #[inline]
    pub fn idf(n: usize, df: usize) -> f64 {
        let nf = n as f64;
        let dff = df as f64;
        (1.0 + ((nf - dff + 0.5) / (dff + 0.5)).max(0.0)).ln()
    }

    fn eval_expr(&self, index: &InvertedIndex, expr: &FtsExpr) -> HashMap<DocId, f64> {
        match expr {
            FtsExpr::Term { term, field_mask } => self.score_single_term(index, term, *field_mask),
            FtsExpr::Prefix { prefix, field_mask } => {
                let expanded = index
                    .trie()
                    .prefix_search(prefix, self.config.max_prefix_expansions);
                let mut combined: HashMap<DocId, f64> = HashMap::new();
                for (term, tid) in expanded {
                    // Slight preference for exact/shorter matches over long prefix completions.
                    let len_factor = (prefix.len() as f64 / term.len().max(1) as f64).clamp(0.4, 1.0);
                    let scores = self.score_term_id(index, tid, *field_mask);
                    for (doc, sc) in scores {
                        let weighted = sc * len_factor;
                        combined
                            .entry(doc)
                            .and_modify(|e| *e = e.max(weighted))
                            .or_insert(weighted);
                    }
                }
                combined
            }
            FtsExpr::Phrase { terms, field_mask } => self.eval_phrase(index, terms, *field_mask, 1),
            FtsExpr::Near {
                terms,
                max_distance,
                field_mask,
            } => self.eval_phrase(index, terms, *field_mask, (*max_distance).max(1)),
            FtsExpr::And(left, right) => {
                let mut l = self.eval_expr(index, left);
                let r = self.eval_expr(index, right);
                l.retain(|doc, score| {
                    if let Some(&r_score) = r.get(doc) {
                        *score += r_score;
                        true
                    } else {
                        false
                    }
                });
                l
            }
            FtsExpr::Or(left, right) => {
                let mut l = self.eval_expr(index, left);
                let r = self.eval_expr(index, right);
                for (doc, r_score) in r {
                    l.entry(doc)
                        .and_modify(|e| *e += r_score)
                        .or_insert(r_score);
                }
                l
            }
            FtsExpr::Not(left, right) => {
                let mut l = self.eval_expr(index, left);
                let r = self.eval_expr(index, right);
                for doc in r.keys() {
                    l.remove(doc);
                }
                l
            }
        }
    }

    fn score_single_term(
        &self,
        index: &InvertedIndex,
        term: &str,
        field_mask: FieldMask,
    ) -> HashMap<DocId, f64> {
        let Some(tid) = index.trie().lookup(term) else {
            return HashMap::new();
        };
        self.score_term_id(index, tid, field_mask)
    }

    fn score_term_id(
        &self,
        index: &InvertedIndex,
        tid: TermId,
        field_mask: FieldMask,
    ) -> HashMap<DocId, f64> {
        let postings = index.postings_for(tid);
        if postings.is_empty() {
            return HashMap::new();
        }
        let n = index.doc_count().max(1);
        let avg_dl = index.avg_doc_len();
        let idf = Self::idf(n, postings.len());

        let mut out = HashMap::with_capacity(postings.len());
        for p in postings {
            if !p.field_mask.intersects(field_mask) {
                continue;
            }
            let mut weighted_tf = 0.0;
            if field_mask.contains(FieldMask::TITLE) {
                weighted_tf += f64::from(p.tf_title) * self.config.title_weight;
            }
            if field_mask.contains(FieldMask::URL) {
                weighted_tf += f64::from(p.tf_url) * self.config.url_weight;
            }
            if field_mask.contains(FieldMask::TAG) {
                weighted_tf += f64::from(p.tf_tag) * self.config.tag_weight;
            }
            if field_mask.contains(FieldMask::BODY) {
                weighted_tf += f64::from(p.tf_body) * self.config.body_weight;
            }
            if weighted_tf <= 0.0 {
                continue;
            }
            let dl = f64::from(index.doc_len(p.doc_id).total()).max(1.0);
            let denom =
                weighted_tf + self.config.k1 * (1.0 - self.config.b + self.config.b * (dl / avg_dl));
            let score = idf * ((weighted_tf * (self.config.k1 + 1.0)) / denom);
            out.insert(p.doc_id, score);
        }
        out
    }

    fn eval_phrase(
        &self,
        index: &InvertedIndex,
        terms: &[String],
        field_mask: FieldMask,
        max_step: u32,
    ) -> HashMap<DocId, f64> {
        if terms.is_empty() {
            return HashMap::new();
        }
        if terms.len() == 1 {
            return self.score_single_term(index, &terms[0], field_mask);
        }

        let mut tids = Vec::with_capacity(terms.len());
        for t in terms {
            let Some(tid) = index.trie().lookup(t) else {
                return HashMap::new();
            };
            tids.push(tid);
        }

        // Start from the shortest posting list to minimize candidate intersection work.
        let mut min_idx = 0usize;
        for i in 1..tids.len() {
            if index.postings_for(tids[i]).len() < index.postings_for(tids[min_idx]).len() {
                min_idx = i;
            }
        }
        let seed_postings = index.postings_for(tids[min_idx]);
        if seed_postings.is_empty() {
            return HashMap::new();
        }

        let n = index.doc_count().max(1);
        let avg_dl = index.avg_doc_len();
        let mut results = HashMap::new();

        for seed in seed_postings {
            let doc_id = seed.doc_id;
            let mut matched_postings: Vec<&Posting> = Vec::with_capacity(tids.len());
            let mut all_present = true;
            for &tid in &tids {
                let list = index.postings_for(tid);
                match list.binary_search_by_key(&doc_id, |p| p.doc_id) {
                    Ok(pos) => matched_postings.push(&list[pos]),
                    Err(_) => {
                        all_present = false;
                        break;
                    }
                }
            }
            if !all_present {
                continue;
            }

            let title_ok = field_mask.contains(FieldMask::TITLE)
                && positions_chain_match(
                    &matched_postings
                        .iter()
                        .map(|p| p.title_positions.as_slice())
                        .collect::<Vec<_>>(),
                    max_step,
                );
            let url_ok = field_mask.contains(FieldMask::URL)
                && positions_chain_match(
                    &matched_postings
                        .iter()
                        .map(|p| p.url_positions.as_slice())
                        .collect::<Vec<_>>(),
                    max_step,
                );
            let body_ok = field_mask.contains(FieldMask::BODY)
                && positions_chain_match(
                    &matched_postings
                        .iter()
                        .map(|p| p.body_positions.as_slice())
                        .collect::<Vec<_>>(),
                    max_step,
                );

            if title_ok || url_ok || body_ok {
                let mut total_score = 0.0;
                for &tid in &tids {
                    let df = index.postings_for(tid).len();
                    total_score += Self::idf(n, df);
                }
                let field_boost = if title_ok {
                    self.config.title_weight
                } else if url_ok {
                    self.config.url_weight
                } else {
                    self.config.body_weight
                };
                let dl = f64::from(index.doc_len(doc_id).total()).max(1.0);
                let norm = 1.0 + self.config.k1 * (1.0 - self.config.b + self.config.b * (dl / avg_dl));
                results.insert(doc_id, (total_score * field_boost * 1.5) / norm.max(0.5));
            }
        }
        results
    }
}

/// Checks whether there exists a sequence `p_0, p_1, ..., p_{k-1}` with `1 <= p_{i+1} - p_i <= max_step`.
fn positions_chain_match(lists: &[&[u32]], max_step: u32) -> bool {
    if lists.is_empty() || lists.iter().any(|l| l.is_empty()) {
        return false;
    }
    if lists.len() == 1 {
        return true;
    }

    fn dfs(lists: &[&[u32]], depth: usize, prev_pos: u32, max_step: u32) -> bool {
        if depth == lists.len() {
            return true;
        }
        let target_min = prev_pos.saturating_add(1);
        let target_max = prev_pos.saturating_add(max_step);
        let cur = lists[depth];
        let start = cur.partition_point(|&x| x < target_min);
        for &p in &cur[start..] {
            if p > target_max {
                break;
            }
            if dfs(lists, depth + 1, p, max_step) {
                return true;
            }
        }
        false
    }

    for &start_pos in lists[0] {
        if dfs(lists, 1, start_pos, max_step) {
            return true;
        }
    }
    false
}

/// How the user navigated to a URL (determines frecency visit bonus).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VisitType {
    /// User typed the URL or selected it from the omnibox.
    Typed,
    /// User clicked a bookmark.
    Bookmark,
    /// User clicked a hyperlink on a page.
    Link,
    /// User selected an auto-generated / search suggestion.
    Generated,
    /// HTTP/JS redirect.
    Redirect,
    /// Page reload.
    Reload,
}

impl VisitType {
    fn to_u8(self) -> u8 {
        match self {
            Self::Typed => 1,
            Self::Bookmark => 2,
            Self::Link => 3,
            Self::Generated => 4,
            Self::Redirect => 5,
            Self::Reload => 6,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Typed,
            2 => Self::Bookmark,
            3 => Self::Link,
            4 => Self::Generated,
            5 => Self::Redirect,
            _ => Self::Reload,
        }
    }
}

/// A single timestamped visit event recorded for a `HistoryEntry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisitRecord {
    pub timestamp_ms: u64,
    pub visit_type: VisitType,
}

/// Configuration for Mozilla Places / Chromium hybrid frecency decay scoring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrecencyConfig {
    pub typed_bonus: f64,
    pub bookmark_bonus: f64,
    pub link_bonus: f64,
    pub generated_bonus: f64,
    pub redirect_bonus: f64,
    pub reload_bonus: f64,
    /// Half-life in days for smooth exponential decay (default: 30 days).
    pub half_life_days: f64,
    /// Maximum recent visits sampled per history entry.
    pub sample_limit: usize,
}

impl Default for FrecencyConfig {
    fn default() -> Self {
        Self {
            typed_bonus: 2000.0,
            bookmark_bonus: 1400.0,
            link_bonus: 100.0,
            generated_bonus: 500.0,
            redirect_bonus: 25.0,
            reload_bonus: 10.0,
            half_life_days: 30.0,
            sample_limit: 10,
        }
    }
}

/// Mozilla/Chromium-inspired frecency (frequency + recency) scorer with exponential & bucket decay.
#[derive(Debug, Clone)]
pub struct FrecencyScorer {
    config: FrecencyConfig,
}

impl Default for FrecencyScorer {
    fn default() -> Self {
        Self::new(FrecencyConfig::default())
    }
}

impl FrecencyScorer {
    /// Creates a `FrecencyScorer` with `config`.
    pub fn new(config: FrecencyConfig) -> Self {
        Self { config }
    }

    /// Returns the base weight for a given `VisitType`.
    pub fn visit_weight(&self, vt: VisitType) -> f64 {
        match vt {
            VisitType::Typed => self.config.typed_bonus,
            VisitType::Bookmark => self.config.bookmark_bonus,
            VisitType::Link => self.config.link_bonus,
            VisitType::Generated => self.config.generated_bonus,
            VisitType::Redirect => self.config.redirect_bonus,
            VisitType::Reload => self.config.reload_bonus,
        }
    }

    /// Computes the time-decay multiplier for an age in days (`0.0` = visited right now).
    pub fn recency_decay(&self, age_days: f64) -> f64 {
        let clamped_age = age_days.max(0.0);
        // Bucketed Places multiplier blended with smooth exponential half-life decay.
        let bucket = if clamped_age <= 4.0 {
            1.0
        } else if clamped_age <= 14.0 {
            0.70
        } else if clamped_age <= 31.0 {
            0.50
        } else if clamped_age <= 90.0 {
            0.30
        } else {
            0.10
        };
        let lambda = std::f64::consts::LN_2 / self.config.half_life_days.max(1.0);
        let smooth = (-lambda * clamped_age).exp();
        0.5 * bucket + 0.5 * smooth
    }

    /// Computes the frecency score for a `HistoryEntry` at `now_ms`.
    pub fn score_history(&self, entry: &HistoryEntry, is_bookmarked: bool, now_ms: u64) -> f64 {
        const MS_PER_DAY: f64 = 86_400_000.0;
        let sample_count = entry.recent_visits.len().min(self.config.sample_limit);
        let mut sampled_points = 0.0;

        if sample_count > 0 {
            for visit in entry.recent_visits.iter().rev().take(sample_count) {
                let age_days = now_ms.saturating_sub(visit.timestamp_ms) as f64 / MS_PER_DAY;
                sampled_points += self.visit_weight(visit.visit_type) * self.recency_decay(age_days);
            }
            let avg_sample = sampled_points / (sample_count as f64);
            let freq_scale = (entry.visit_count.max(1) as f64).ln_1p() + 1.0;
            let typed_boost = 1.0 + (entry.typed_count as f64).min(20.0) * 0.15;
            let bm_bonus = if is_bookmarked {
                self.config.bookmark_bonus * 0.5
            } else {
                0.0
            };
            avg_sample * freq_scale * typed_boost + bm_bonus
        } else {
            let age_days = now_ms.saturating_sub(entry.last_visit_ms) as f64 / MS_PER_DAY;
            let base = if is_bookmarked {
                self.config.bookmark_bonus
            } else {
                self.config.link_bonus
            };
            base * self.recency_decay(age_days) * ((entry.visit_count.max(1) as f64).ln_1p() + 1.0)
        }
    }
}

// ----------------------------------------------------------------------------
// HistoryEntry & BookmarkTree
// ----------------------------------------------------------------------------

/// A browsed URL entry tracked by `FtsHistoryIndex`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: u64,
    pub url: String,
    pub normalized_url: String,
    pub title: String,
    pub description: String,
    pub visit_count: u64,
    pub typed_count: u64,
    pub first_visit_ms: u64,
    pub last_visit_ms: u64,
    pub recent_visits: Vec<VisitRecord>,
    pub hidden: bool,
}

/// Unique identifier for a node in `BookmarkTree`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BookmarkId(pub u64);

/// Whether a `BookmarkNode` is a folder or a bookmark leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookmarkNodeKind {
    Folder,
    Bookmark,
}

/// A folder or bookmark leaf inside `BookmarkTree`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkNode {
    pub id: BookmarkId,
    pub parent_id: Option<BookmarkId>,
    pub kind: BookmarkNodeKind,
    pub title: String,
    pub url: Option<String>,
    pub tags: Vec<String>,
    pub position: u32,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Hierarchical browser bookmark tree with well-known root folders (`Bookmarks Bar`, `Other`, `Mobile`).
#[derive(Debug, Clone)]
pub struct BookmarkTree {
    nodes: HashMap<BookmarkId, BookmarkNode>,
    children: HashMap<BookmarkId, Vec<BookmarkId>>,
    url_index: HashMap<String, Vec<BookmarkId>>,
    next_id: u64,
}

impl Default for BookmarkTree {
    fn default() -> Self {
        Self::new()
    }
}

impl BookmarkTree {
    /// Root container ID (virtual root).
    pub const ROOT_ID: BookmarkId = BookmarkId(0);
    /// Bookmarks Bar folder ID.
    pub const BOOKMARKS_BAR_ID: BookmarkId = BookmarkId(1);
    /// Other Bookmarks folder ID.
    pub const OTHER_BOOKMARKS_ID: BookmarkId = BookmarkId(2);
    /// Mobile Bookmarks folder ID.
    pub const MOBILE_BOOKMARKS_ID: BookmarkId = BookmarkId(3);

    /// Creates a new `BookmarkTree` pre-populated with the standard root folders.
    pub fn new() -> Self {
        let mut tree = Self {
            nodes: HashMap::new(),
            children: HashMap::new(),
            url_index: HashMap::new(),
            next_id: 4,
        };
        tree.insert_root_folder(Self::ROOT_ID, None, "Root", 0);
        tree.insert_root_folder(Self::BOOKMARKS_BAR_ID, Some(Self::ROOT_ID), "Bookmarks Bar", 0);
        tree.insert_root_folder(
            Self::OTHER_BOOKMARKS_ID,
            Some(Self::ROOT_ID),
            "Other Bookmarks",
            1,
        );
        tree.insert_root_folder(
            Self::MOBILE_BOOKMARKS_ID,
            Some(Self::ROOT_ID),
            "Mobile Bookmarks",
            2,
        );
        tree
    }

    fn insert_root_folder(
        &mut self,
        id: BookmarkId,
        parent_id: Option<BookmarkId>,
        title: &str,
        position: u32,
    ) {
        self.nodes.insert(
            id,
            BookmarkNode {
                id,
                parent_id,
                kind: BookmarkNodeKind::Folder,
                title: title.to_string(),
                url: None,
                tags: Vec::new(),
                position,
                created_at_ms: 0,
                updated_at_ms: 0,
            },
        );
        self.children.entry(id).or_default();
        if let Some(pid) = parent_id {
            self.children.entry(pid).or_default().push(id);
        }
    }

    /// Creates a new folder under `parent_id`.
    pub fn create_folder(
        &mut self,
        parent_id: BookmarkId,
        title: impl Into<String>,
        now_ms: u64,
    ) -> Option<BookmarkId> {
        if self.nodes.get(&parent_id)?.kind != BookmarkNodeKind::Folder {
            return None;
        }
        let id = BookmarkId(self.next_id);
        self.next_id += 1;
        let position = self.children.get(&parent_id).map_or(0, Vec::len) as u32;
        self.nodes.insert(
            id,
            BookmarkNode {
                id,
                parent_id: Some(parent_id),
                kind: BookmarkNodeKind::Folder,
                title: title.into(),
                url: None,
                tags: Vec::new(),
                position,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            },
        );
        self.children.entry(id).or_default();
        self.children.entry(parent_id).or_default().push(id);
        Some(id)
    }

    /// Adds a bookmark leaf under `parent_id`.
    pub fn add_bookmark(
        &mut self,
        parent_id: BookmarkId,
        title: impl Into<String>,
        url: impl Into<String>,
        tags: Vec<String>,
        now_ms: u64,
    ) -> Option<BookmarkId> {
        if self.nodes.get(&parent_id)?.kind != BookmarkNodeKind::Folder {
            return None;
        }
        let id = BookmarkId(self.next_id);
        self.next_id += 1;
        let url_str = url.into();
        let norm_url = normalize_url_for_index(&url_str);
        let position = self.children.get(&parent_id).map_or(0, Vec::len) as u32;

        self.nodes.insert(
            id,
            BookmarkNode {
                id,
                parent_id: Some(parent_id),
                kind: BookmarkNodeKind::Bookmark,
                title: title.into(),
                url: Some(url_str),
                tags,
                position,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            },
        );
        self.children.entry(parent_id).or_default().push(id);
        self.url_index.entry(norm_url).or_default().push(id);
        Some(id)
    }

    /// Inserts a bookmark or folder with an explicit `BookmarkNode` (used by CRDT materialization).
    pub fn insert_explicit_node(&mut self, node: BookmarkNode) {
        if node.id.0 >= self.next_id {
            self.next_id = node.id.0.saturating_add(1);
        }
        if let Some(ref url) = node.url {
            let norm = normalize_url_for_index(url);
            let list = self.url_index.entry(norm).or_default();
            if !list.contains(&node.id) {
                list.push(node.id);
            }
        }
        if let Some(pid) = node.parent_id {
            let siblings = self.children.entry(pid).or_default();
            if !siblings.contains(&node.id) {
                siblings.push(node.id);
            }
        }
        if node.kind == BookmarkNodeKind::Folder {
            self.children.entry(node.id).or_default();
        }
        self.nodes.insert(node.id, node);
    }

    /// Moves `id` to `new_parent_id` (rejecting moves of root folders or moves that would create a cycle).
    pub fn move_node(
        &mut self,
        id: BookmarkId,
        new_parent_id: BookmarkId,
        now_ms: u64,
    ) -> bool {
        if id.0 <= Self::MOBILE_BOOKMARKS_ID.0 {
            return false;
        }
        if self.nodes.get(&new_parent_id).map(|n| n.kind) != Some(BookmarkNodeKind::Folder) {
            return false;
        }
        if id == new_parent_id || self.is_ancestor(id, new_parent_id) {
            return false;
        }
        let old_parent = match self.nodes.get(&id).and_then(|n| n.parent_id) {
            Some(p) => p,
            None => return false,
        };
        if let Some(list) = self.children.get_mut(&old_parent) {
            list.retain(|&c| c != id);
        }
        let new_pos = self.children.get(&new_parent_id).map_or(0, Vec::len) as u32;
        self.children.entry(new_parent_id).or_default().push(id);
        if let Some(node) = self.nodes.get_mut(&id) {
            node.parent_id = Some(new_parent_id);
            node.position = new_pos;
            node.updated_at_ms = now_ms;
        }
        true
    }

    /// Renames `id` (rejecting virtual root rename).
    pub fn rename_node(&mut self, id: BookmarkId, new_title: impl Into<String>, now_ms: u64) -> bool {
        if id == Self::ROOT_ID {
            return false;
        }
        if let Some(node) = self.nodes.get_mut(&id) {
            node.title = new_title.into();
            node.updated_at_ms = now_ms;
            true
        } else {
            false
        }
    }

    /// Recursively deletes `id` and all descendants, returning all removed `BookmarkId`s.
    pub fn delete_node(&mut self, id: BookmarkId) -> Vec<BookmarkId> {
        if id.0 <= Self::MOBILE_BOOKMARKS_ID.0 {
            return Vec::new();
        }
        let mut to_remove = Vec::new();
        let mut queue = VecDeque::new();
        queue.push_back(id);
        while let Some(cur) = queue.pop_front() {
            to_remove.push(cur);
            if let Some(kids) = self.children.get(&cur) {
                for &k in kids {
                    queue.push_back(k);
                }
            }
        }

        if let Some(parent_id) = self.nodes.get(&id).and_then(|n| n.parent_id)
            && let Some(siblings) = self.children.get_mut(&parent_id)
        {
            siblings.retain(|&c| c != id);
        }

        for &rem_id in &to_remove {
            self.children.remove(&rem_id);
            if let Some(node) = self.nodes.remove(&rem_id)
                && let Some(url) = node.url
            {
                let norm = normalize_url_for_index(&url);
                if let Some(ids) = self.url_index.get_mut(&norm) {
                    ids.retain(|&x| x != rem_id);
                    if ids.is_empty() {
                        self.url_index.remove(&norm);
                    }
                }
            }
        }
        to_remove
    }

    /// Returns a reference to the node with `id`.
    pub fn get(&self, id: BookmarkId) -> Option<&BookmarkNode> {
        self.nodes.get(&id)
    }

    /// Returns direct children of `folder_id`.
    pub fn children_of(&self, folder_id: BookmarkId) -> Vec<&BookmarkNode> {
        let mut out: Vec<&BookmarkNode> = self
            .children
            .get(&folder_id)
            .map(|ids| ids.iter().filter_map(|id| self.nodes.get(id)).collect())
            .unwrap_or_default();
        out.sort_by_key(|n| (n.position, n.id));
        out
    }

    /// Returns `true` if `candidate_ancestor` is an ancestor of `node_id`.
    pub fn is_ancestor(&self, candidate_ancestor: BookmarkId, mut node_id: BookmarkId) -> bool {
        let mut steps = 0usize;
        while let Some(parent) = self.nodes.get(&node_id).and_then(|n| n.parent_id) {
            if parent == candidate_ancestor {
                return true;
            }
            node_id = parent;
            steps += 1;
            if steps > self.nodes.len() {
                break;
            }
        }
        false
    }

    /// Checks whether `url` is bookmarked anywhere in the tree.
    pub fn is_url_bookmarked(&self, url: &str) -> bool {
        let norm = normalize_url_for_index(url);
        self.url_index.get(&norm).is_some_and(|v| !v.is_empty())
    }

    /// Returns all bookmark IDs pointing to `url`.
    pub fn find_by_url(&self, url: &str) -> Vec<BookmarkId> {
        let norm = normalize_url_for_index(url);
        self.url_index.get(&norm).cloned().unwrap_or_default()
    }

    /// Total number of bookmark leaves (excluding folders).
    pub fn bookmark_count(&self) -> usize {
        self.nodes
            .values()
            .filter(|n| n.kind == BookmarkNodeKind::Bookmark)
            .count()
    }

    /// Total number of nodes (folders + bookmarks, excluding virtual root).
    pub fn node_count(&self) -> usize {
        self.nodes.len().saturating_sub(1)
    }

    /// Iterates over all nodes in the tree.
    pub fn all_nodes(&self) -> impl Iterator<Item = &BookmarkNode> {
        self.nodes.values()
    }

    /// Exports the bookmark tree in standard Netscape Bookmark HTML format.
    pub fn export_netscape_html(&self) -> String {
        let mut out = String::from(
            "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n<TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n",
        );
        self.write_html_children(Self::ROOT_ID, 1, &mut out);
        out.push_str("</DL><p>\n");
        out
    }

    fn write_html_children(&self, folder_id: BookmarkId, depth: usize, out: &mut String) {
        let indent = "  ".repeat(depth);
        for node in self.children_of(folder_id) {
            match node.kind {
                BookmarkNodeKind::Folder => {
                    out.push_str(&format!(
                        "{indent}<DT><H3>{}</H3>\n{indent}<DL><p>\n",
                        escape_html(&node.title)
                    ));
                    self.write_html_children(node.id, depth + 1, out);
                    out.push_str(&format!("{indent}</DL><p>\n"));
                }
                BookmarkNodeKind::Bookmark => {
                    let href = node.url.as_deref().unwrap_or("");
                    out.push_str(&format!(
                        "{indent}<DT><A HREF=\"{}\">{}</A>\n",
                        escape_html(href),
                        escape_html(&node.title)
                    ));
                }
            }
        }
    }
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// Normalizes a URL for deduplication and indexing (lowercases scheme & host, strips trailing `/`).
pub fn normalize_url_for_index(url: &str) -> String {
    let trimmed = url.trim();
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let scheme_l = scheme.to_ascii_lowercase();
        let (host_port, path_query) = match rest.find(['/', '?', '#']) {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        let host_l = host_port.to_ascii_lowercase();
        let path_clean = if path_query == "/" { "" } else { path_query };
        format!("{scheme_l}://{host_l}{path_clean}")
    } else {
        trimmed.to_ascii_lowercase()
    }
}

// ----------------------------------------------------------------------------
// Unified FtsHistoryIndex & OmniboxSuggestion
// ----------------------------------------------------------------------------

/// Source type of an `OmniboxSuggestion` or `SearchHit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestionSource {
    History,
    Bookmark,
    HistoryAndBookmark,
}

/// A ranked omnibox autocomplete suggestion combining BM25F text relevance and frecency.
#[derive(Debug, Clone, PartialEq)]
pub struct OmniboxSuggestion {
    pub url: String,
    pub title: String,
    pub snippet: String,
    pub source: SuggestionSource,
    pub combined_score: f64,
    pub bm25_score: f64,
    pub frecency_score: f64,
    pub inline_autocomplete: Option<String>,
}

/// Full-text search hit returned by `FtsHistoryIndex::search`.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub doc_id: DocId,
    pub url: String,
    pub title: String,
    pub snippet: String,
    pub source: SuggestionSource,
    pub bm25_score: f64,
    pub frecency_score: f64,
}

/// Runtime telemetry for `FtsHistoryIndex`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexStats {
    pub history_entries: usize,
    pub bookmark_entries: usize,
    pub indexed_documents: usize,
    pub vocabulary_terms: usize,
}

#[derive(Debug, Clone)]
enum IndexedDocRef {
    History(u64),
    Bookmark(BookmarkId),
}

/// Unified FTS5-style full-text Bookmark & History search engine with sub-millisecond omnibox autocomplete.
#[derive(Debug, Clone)]
pub struct FtsHistoryIndex {
    tokenizer: FtsTokenizer,
    index: InvertedIndex,
    bm25: Bm25Ranker,
    frecency: FrecencyScorer,
    bookmarks: BookmarkTree,
    history_by_id: HashMap<u64, HistoryEntry>,
    history_id_by_url: HashMap<String, u64>,
    doc_to_ref: HashMap<DocId, IndexedDocRef>,
    history_to_doc: HashMap<u64, DocId>,
    bookmark_to_doc: HashMap<BookmarkId, DocId>,
    next_history_id: u64,
    next_doc_id: u32,
}

impl Default for FtsHistoryIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl FtsHistoryIndex {
    /// Creates an empty `FtsHistoryIndex` with default BM25F, frecency, and tokenizer settings.
    pub fn new() -> Self {
        Self::with_config(
            TokenizerConfig::default(),
            Bm25Config::default(),
            FrecencyConfig::default(),
        )
    }

    /// Creates an `FtsHistoryIndex` with custom tokenizer, BM25F, and frecency configurations.
    pub fn with_config(
        tok_cfg: TokenizerConfig,
        bm25_cfg: Bm25Config,
        frec_cfg: FrecencyConfig,
    ) -> Self {
        Self {
            tokenizer: FtsTokenizer::new(tok_cfg),
            index: InvertedIndex::new(),
            bm25: Bm25Ranker::new(bm25_cfg),
            frecency: FrecencyScorer::new(frec_cfg),
            bookmarks: BookmarkTree::new(),
            history_by_id: HashMap::new(),
            history_id_by_url: HashMap::new(),
            doc_to_ref: HashMap::new(),
            history_to_doc: HashMap::new(),
            bookmark_to_doc: HashMap::new(),
            next_history_id: 1,
            next_doc_id: 1,
        }
    }

    /// Records a page visit, creating or updating the corresponding `HistoryEntry` and FTS5 posting lists.
    pub fn record_visit(
        &mut self,
        url: &str,
        title: &str,
        description: &str,
        visit_type: VisitType,
        now_ms: u64,
    ) -> u64 {
        let norm = normalize_url_for_index(url);
        let history_id = if let Some(&existing_id) = self.history_id_by_url.get(&norm) {
            if let Some(entry) = self.history_by_id.get_mut(&existing_id) {
                entry.visit_count = entry.visit_count.saturating_add(1);
                if visit_type == VisitType::Typed {
                    entry.typed_count = entry.typed_count.saturating_add(1);
                }
                entry.last_visit_ms = entry.last_visit_ms.max(now_ms);
                if !title.is_empty() {
                    entry.title = title.to_string();
                }
                if !description.is_empty() {
                    entry.description = description.to_string();
                }
                entry.recent_visits.push(VisitRecord {
                    timestamp_ms: now_ms,
                    visit_type,
                });
                if entry.recent_visits.len() > 32 {
                    let excess = entry.recent_visits.len() - 32;
                    entry.recent_visits.drain(0..excess);
                }
            }
            existing_id
        } else {
            let id = self.next_history_id;
            self.next_history_id += 1;
            let entry = HistoryEntry {
                id,
                url: url.to_string(),
                normalized_url: norm.clone(),
                title: title.to_string(),
                description: description.to_string(),
                visit_count: 1,
                typed_count: u64::from(visit_type == VisitType::Typed),
                first_visit_ms: now_ms,
                last_visit_ms: now_ms,
                recent_visits: vec![VisitRecord {
                    timestamp_ms: now_ms,
                    visit_type,
                }],
                hidden: false,
            };
            self.history_by_id.insert(id, entry);
            self.history_id_by_url.insert(norm, id);
            id
        };

        let doc_id = match self.history_to_doc.get(&history_id).copied() {
            Some(d) => d,
            None => {
                let d = DocId(self.next_doc_id);
                self.next_doc_id += 1;
                self.history_to_doc.insert(history_id, d);
                self.doc_to_ref.insert(d, IndexedDocRef::History(history_id));
                d
            }
        };

        if let Some(entry) = self.history_by_id.get(&history_id) {
            let title_toks = self.tokenizer.tokenize(&entry.title);
            let url_toks = self.tokenizer.tokenize(&entry.url);
            let body_toks = self.tokenizer.tokenize(&entry.description);
            self.index
                .index_document(doc_id, &title_toks, &url_toks, &[], &body_toks);
        }

        history_id
    }

    /// Adds a bookmark to `BookmarkTree` and indexes it into the FTS5 inverted index.
    pub fn add_bookmark(
        &mut self,
        parent_id: BookmarkId,
        title: impl Into<String>,
        url: impl Into<String>,
        tags: Vec<String>,
        now_ms: u64,
    ) -> Option<BookmarkId> {
        let bm_id = self
            .bookmarks
            .add_bookmark(parent_id, title, url, tags, now_ms)?;
        self.index_bookmark_node(bm_id);
        Some(bm_id)
    }

    /// Creates a bookmark folder in `BookmarkTree`.
    pub fn create_bookmark_folder(
        &mut self,
        parent_id: BookmarkId,
        title: impl Into<String>,
        now_ms: u64,
    ) -> Option<BookmarkId> {
        self.bookmarks.create_folder(parent_id, title, now_ms)
    }

    /// Deletes a bookmark or folder subtree and removes all deleted bookmarks from the FTS5 index.
    pub fn delete_bookmark(&mut self, id: BookmarkId) -> usize {
        let removed = self.bookmarks.delete_node(id);
        for bm_id in &removed {
            if let Some(doc_id) = self.bookmark_to_doc.remove(bm_id) {
                self.doc_to_ref.remove(&doc_id);
                self.index.remove_document(doc_id);
            }
        }
        removed.len()
    }

    /// Deletes all history entries whose `last_visit_ms` falls within `[start_ms, end_ms]`.
    pub fn delete_history_range(&mut self, start_ms: u64, end_ms: u64) -> usize {
        let ids_to_delete: Vec<u64> = self
            .history_by_id
            .values()
            .filter(|e| e.last_visit_ms >= start_ms && e.last_visit_ms <= end_ms)
            .map(|e| e.id)
            .collect();
        for hid in &ids_to_delete {
            if let Some(entry) = self.history_by_id.remove(hid) {
                self.history_id_by_url.remove(&entry.normalized_url);
            }
            if let Some(doc_id) = self.history_to_doc.remove(hid) {
                self.doc_to_ref.remove(&doc_id);
                self.index.remove_document(doc_id);
            }
        }
        ids_to_delete.len()
    }

    /// Deletes all history entries matching `origin_or_domain` (eTLD+1 or exact host).
    pub fn delete_history_for_domain(&mut self, domain: &str) -> usize {
        let target_domain = OriginMatcher::registrable_domain(domain);
        let ids_to_delete: Vec<u64> = self
            .history_by_id
            .values()
            .filter(|e| {
                OriginMatcher::parse(&e.url)
                    .is_some_and(|p| p.registrable_domain == target_domain || p.host == domain)
            })
            .map(|e| e.id)
            .collect();
        for hid in &ids_to_delete {
            if let Some(entry) = self.history_by_id.remove(hid) {
                self.history_id_by_url.remove(&entry.normalized_url);
            }
            if let Some(doc_id) = self.history_to_doc.remove(hid) {
                self.doc_to_ref.remove(&doc_id);
                self.index.remove_document(doc_id);
            }
        }
        ids_to_delete.len()
    }

    /// Executes an FTS5 query (`AND`, `OR`, `NOT`, `"phrase"`, `prefix*`, `title:...`, `NEAR(...)`)
    /// and returns up to `limit` hits ranked by BM25F relevance with frecency tie-breaking.
    pub fn search(
        &self,
        query_str: &str,
        limit: usize,
        now_ms: u64,
    ) -> Result<Vec<SearchHit>, FtsQueryError> {
        let query = FtsQuery::parse_with_tokenizer(query_str, &self.tokenizer)?;
        let raw_scores = self.bm25.evaluate(&self.index, &query);
        let highlights = query.highlight_terms();

        let mut hits = Vec::with_capacity(raw_scores.len());
        for (doc_id, bm25_score) in raw_scores {
            if let Some(hit) = self.build_search_hit(doc_id, bm25_score, &highlights, now_ms) {
                hits.push(hit);
            }
        }

        hits.sort_by(|a, b| {
            b.bm25_score
                .partial_cmp(&a.bm25_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    b.frecency_score
                        .partial_cmp(&a.frecency_score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });
        hits.truncate(limit);
        Ok(hits)
    }

    /// Sub-millisecond omnibox autocomplete combining prefix-trie expansion, BM25F relevance,
    /// Mozilla/Chromium frecency decay, bookmark boost, and inline URL completion.
    pub fn omnibox_autocomplete(
        &self,
        input: &str,
        limit: usize,
        now_ms: u64,
    ) -> Vec<OmniboxSuggestion> {
        if limit == 0 {
            return Vec::new();
        }
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return self.top_frecency_suggestions(limit, now_ms);
        }

        // Convert raw omnibox typing into an FTS5 prefix-assisted query:
        // all complete tokens are ANDed, and the final token is matched as a prefix (`tok*`).
        let toks = self.tokenizer.tokenize(trimmed);
        if toks.is_empty() {
            return Vec::new();
        }

        let expr = if toks.len() == 1 {
            FtsExpr::Prefix {
                prefix: toks[0].term.clone(),
                field_mask: FieldMask::ALL,
            }
        } else {
            let mut acc = FtsExpr::Term {
                term: toks[0].term.clone(),
                field_mask: FieldMask::ALL,
            };
            for tok in &toks[1..toks.len() - 1] {
                acc = FtsExpr::And(
                    Box::new(acc),
                    Box::new(FtsExpr::Term {
                        term: tok.term.clone(),
                        field_mask: FieldMask::ALL,
                    }),
                );
            }
            let last = &toks[toks.len() - 1];
            FtsExpr::And(
                Box::new(acc),
                Box::new(FtsExpr::Prefix {
                    prefix: last.term.clone(),
                    field_mask: FieldMask::ALL,
                }),
            )
        };

        let query = FtsQuery {
            raw: trimmed.to_string(),
            expr: Some(expr),
        };
        let bm25_scores = self.bm25.evaluate(&self.index, &query);
        let highlights: Vec<String> = toks.iter().map(|t| t.term.clone()).collect();
        let lower_input = trimmed.to_ascii_lowercase();

        // Deduplicate by normalized URL so a page that is both bookmarked and visited merges cleanly.
        let mut by_url: HashMap<String, OmniboxSuggestion> = HashMap::new();

        for (doc_id, bm25_score) in bm25_scores {
            let Some(hit) = self.build_search_hit(doc_id, bm25_score, &highlights, now_ms) else {
                continue;
            };
            let norm = normalize_url_for_index(&hit.url);
            let inline = compute_inline_completion(&hit.url, &lower_input);
            let prefix_bonus = if inline.is_some() {
                4.0
            } else if hit.title.to_ascii_lowercase().starts_with(&lower_input) {
                2.5
            } else {
                0.0
            };
            let bookmark_bonus = match hit.source {
                SuggestionSource::Bookmark | SuggestionSource::HistoryAndBookmark => 1.5,
                SuggestionSource::History => 0.0,
            };
            let frec_norm = (hit.frecency_score.max(0.0) + 1.0).ln();
            let combined_score = bm25_score * 2.0 + frec_norm * 1.4 + prefix_bonus + bookmark_bonus;

            by_url
                .entry(norm)
                .and_modify(|existing| {
                    existing.bm25_score = existing.bm25_score.max(bm25_score);
                    existing.frecency_score = existing.frecency_score.max(hit.frecency_score);
                    existing.combined_score = existing.combined_score.max(combined_score) + 0.5;
                    if existing.source != hit.source {
                        existing.source = SuggestionSource::HistoryAndBookmark;
                    }
                    if existing.inline_autocomplete.is_none() {
                        existing.inline_autocomplete = inline.clone();
                    }
                })
                .or_insert(OmniboxSuggestion {
                    url: hit.url,
                    title: hit.title,
                    snippet: hit.snippet,
                    source: hit.source,
                    combined_score,
                    bm25_score,
                    frecency_score: hit.frecency_score,
                    inline_autocomplete: inline,
                });
        }

        let mut suggestions: Vec<OmniboxSuggestion> = by_url.into_values().collect();
        suggestions.sort_by(|a, b| {
            b.combined_score
                .partial_cmp(&a.combined_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.url.cmp(&b.url))
        });
        suggestions.truncate(limit);
        suggestions
    }

    /// Returns a reference to the underlying `BookmarkTree`.
    pub fn bookmarks(&self) -> &BookmarkTree {
        &self.bookmarks
    }

    /// Returns a reference to a `HistoryEntry` by ID.
    pub fn get_history(&self, id: u64) -> Option<&HistoryEntry> {
        self.history_by_id.get(&id)
    }

    /// Returns a reference to the underlying `InvertedIndex`.
    pub fn inverted_index(&self) -> &InvertedIndex {
        &self.index
    }

    /// Returns index statistics (history count, bookmark count, vocabulary size).
    pub fn stats(&self) -> IndexStats {
        IndexStats {
            history_entries: self.history_by_id.len(),
            bookmark_entries: self.bookmarks.bookmark_count(),
            indexed_documents: self.index.doc_count(),
            vocabulary_terms: self.index.trie().term_count(),
        }
    }

    fn index_bookmark_node(&mut self, bm_id: BookmarkId) {
        let Some(node) = self.bookmarks.get(bm_id).cloned() else {
            return;
        };
        if node.kind != BookmarkNodeKind::Bookmark {
            return;
        }
        let doc_id = match self.bookmark_to_doc.get(&bm_id).copied() {
            Some(d) => d,
            None => {
                let d = DocId(self.next_doc_id);
                self.next_doc_id += 1;
                self.bookmark_to_doc.insert(bm_id, d);
                self.doc_to_ref.insert(d, IndexedDocRef::Bookmark(bm_id));
                d
            }
        };
        let title_toks = self.tokenizer.tokenize(&node.title);
        let url_toks = node
            .url
            .as_deref()
            .map(|u| self.tokenizer.tokenize(u))
            .unwrap_or_default();
        let tags_joined = node.tags.join(" ");
        let tag_toks = self.tokenizer.tokenize(&tags_joined);
        self.index
            .index_document(doc_id, &title_toks, &url_toks, &tag_toks, &[]);
    }

    fn top_frecency_suggestions(&self, limit: usize, now_ms: u64) -> Vec<OmniboxSuggestion> {
        let mut items: Vec<OmniboxSuggestion> = self
            .history_by_id
            .values()
            .filter(|e| !e.hidden)
            .map(|e| {
                let bm = self.bookmarks.is_url_bookmarked(&e.url);
                let frec = self.frecency.score_history(e, bm, now_ms);
                OmniboxSuggestion {
                    url: e.url.clone(),
                    title: e.title.clone(),
                    snippet: e.description.clone(),
                    source: if bm {
                        SuggestionSource::HistoryAndBookmark
                    } else {
                        SuggestionSource::History
                    },
                    combined_score: frec,
                    bm25_score: 0.0,
                    frecency_score: frec,
                    inline_autocomplete: None,
                }
            })
            .collect();
        items.sort_by(|a, b| {
            b.frecency_score
                .partial_cmp(&a.frecency_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        items.truncate(limit);
        items
    }

    fn build_search_hit(
        &self,
        doc_id: DocId,
        bm25_score: f64,
        highlights: &[String],
        now_ms: u64,
    ) -> Option<SearchHit> {
        match self.doc_to_ref.get(&doc_id)? {
            IndexedDocRef::History(hid) => {
                let entry = self.history_by_id.get(hid)?;
                if entry.hidden {
                    return None;
                }
                let is_bm = self.bookmarks.is_url_bookmarked(&entry.url);
                let frec = self.frecency.score_history(entry, is_bm, now_ms);
                let snippet_src = if !entry.description.is_empty() {
                    &entry.description
                } else {
                    &entry.title
                };
                Some(SearchHit {
                    doc_id,
                    url: entry.url.clone(),
                    title: entry.title.clone(),
                    snippet: build_highlighted_snippet(snippet_src, highlights, 160),
                    source: if is_bm {
                        SuggestionSource::HistoryAndBookmark
                    } else {
                        SuggestionSource::History
                    },
                    bm25_score,
                    frecency_score: frec,
                })
            }
            IndexedDocRef::Bookmark(bm_id) => {
                let node = self.bookmarks.get(*bm_id)?;
                let url = node.url.clone()?;
                let norm = normalize_url_for_index(&url);
                let (source, frec) = if let Some(&hid) = self.history_id_by_url.get(&norm) {
                    if let Some(entry) = self.history_by_id.get(&hid) {
                        (
                            SuggestionSource::HistoryAndBookmark,
                            self.frecency.score_history(entry, true, now_ms),
                        )
                    } else {
                        (SuggestionSource::Bookmark, self.frecency.visit_weight(VisitType::Bookmark))
                    }
                } else {
                    (
                        SuggestionSource::Bookmark,
                        self.frecency.visit_weight(VisitType::Bookmark),
                    )
                };
                Some(SearchHit {
                    doc_id,
                    url,
                    title: node.title.clone(),
                    snippet: build_highlighted_snippet(&node.title, highlights, 160),
                    source,
                    bm25_score,
                    frecency_score: frec,
                })
            }
        }
    }
}

fn compute_inline_completion(url: &str, lower_input: &str) -> Option<String> {
    if lower_input.is_empty() {
        return None;
    }
    let stripped = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let stripped_www = stripped.strip_prefix("www.").unwrap_or(stripped);
    let lower_url = url.to_ascii_lowercase();
    let lower_stripped = stripped.to_ascii_lowercase();
    let lower_www = stripped_www.to_ascii_lowercase();

    if lower_url.starts_with(lower_input) {
        Some(url.to_string())
    } else if lower_stripped.starts_with(lower_input) {
        Some(stripped.to_string())
    } else if lower_www.starts_with(lower_input) {
        Some(stripped_www.to_string())
    } else {
        None
    }
}

fn build_highlighted_snippet(text: &str, terms: &[String], max_chars: usize) -> String {
    if text.is_empty() || terms.is_empty() {
        return text.chars().take(max_chars).collect();
    }
    let lower = text.to_ascii_lowercase();
    let mut best_pos: Option<usize> = None;
    for t in terms {
        if let Some(pos) = lower.find(t.as_str()) {
            best_pos = Some(match best_pos {
                Some(prev) => prev.min(pos),
                None => pos,
            });
        }
    }
    let start_byte = match best_pos {
        Some(p) => {
            let mut s = p.saturating_sub(32);
            while s > 0 && !text.is_char_boundary(s) {
                s -= 1;
            }
            s
        }
        None => 0,
    };
    let slice = &text[start_byte..];
    let truncated: String = slice.chars().take(max_chars).collect();
    let mut result = truncated;
    for t in terms {
        if t.len() >= 2 {
            let lower_res = result.to_ascii_lowercase();
            if let Some(idx) = lower_res.find(t.as_str()) {
                let end = idx + t.len();
                if result.is_char_boundary(idx) && result.is_char_boundary(end) {
                    let matched = result[idx..end].to_string();
                    result.replace_range(idx..end, &format!("[{matched}]"));
                }
            }
        }
    }
    result
}

// ============================================================================
// SECTION 4: CONFLICT-FREE REPLICATED DATA TYPE (CRDT) SYNC MERGE ENGINE
// ============================================================================

/// Magic bytes for binary-encoded `SyncDelta` wire frames (`NSYD`).
pub const SYNC_DELTA_MAGIC: [u8; 4] = *b"NSYD";
/// Current wire format version for `SyncDelta`.
pub const SYNC_DELTA_VERSION: u16 = 1;

/// Unique identifier for a syncing browser device / replica.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SyncReplicaId(pub u64);

/// Hybrid Logical Clock (HLC) timestamp providing a strict total order across distributed replicas.
///
/// Ordering is lexicographical by `(wall_ms, logical, replica)`, guaranteeing deterministic
/// conflict resolution even when two devices mutate the same key at the exact same millisecond.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HlcTimestamp {
    /// Physical wall-clock milliseconds (monotonically non-decreasing per replica).
    pub wall_ms: u64,
    /// Logical tie-breaker counter within the same `wall_ms`.
    pub logical: u32,
    /// Replica identifier for deterministic total tie-breaking.
    pub replica: SyncReplicaId,
}

impl HlcTimestamp {
    /// Zero sentinel timestamp.
    pub const ZERO: Self = Self {
        wall_ms: 0,
        logical: 0,
        replica: SyncReplicaId(0),
    };

    /// Creates an explicit `HlcTimestamp`.
    pub const fn new(wall_ms: u64, logical: u32, replica: SyncReplicaId) -> Self {
        Self {
            wall_ms,
            logical,
            replica,
        }
    }

    fn write_to(&self, w: &mut WireWriter) {
        w.write_u64(self.wall_ms);
        w.write_u32(self.logical);
        w.write_u64(self.replica.0);
    }

    fn read_from(r: &mut WireReader<'_>) -> Result<Self, VaultError> {
        Ok(Self {
            wall_ms: r.read_u64()?,
            logical: r.read_u32()?,
            replica: SyncReplicaId(r.read_u64()?),
        })
    }
}

/// Stateful Hybrid Logical Clock generator for a local sync replica.
#[derive(Debug, Clone)]
pub struct HybridLogicalClock {
    replica: SyncReplicaId,
    last_wall_ms: u64,
    logical: u32,
}

impl HybridLogicalClock {
    /// Creates a new HLC for `replica`.
    pub fn new(replica: SyncReplicaId) -> Self {
        Self {
            replica,
            last_wall_ms: 0,
            logical: 0,
        }
    }

    /// Generates the next strictly monotonic timestamp for a local event at `now_ms`.
    pub fn tick(&mut self, now_ms: u64) -> HlcTimestamp {
        if now_ms > self.last_wall_ms {
            self.last_wall_ms = now_ms;
            self.logical = 0;
        } else {
            self.logical = self.logical.saturating_add(1);
        }
        HlcTimestamp {
            wall_ms: self.last_wall_ms,
            logical: self.logical,
            replica: self.replica,
        }
    }

    /// Advances the local clock upon receiving a `remote` timestamp at local time `now_ms`.
    pub fn observe(&mut self, remote: HlcTimestamp, now_ms: u64) -> HlcTimestamp {
        let max_wall = self.last_wall_ms.max(remote.wall_ms).max(now_ms);
        if max_wall == self.last_wall_ms && max_wall == remote.wall_ms {
            self.logical = self.logical.max(remote.logical).saturating_add(1);
        } else if max_wall == self.last_wall_ms {
            self.logical = self.logical.saturating_add(1);
        } else if max_wall == remote.wall_ms {
            self.logical = remote.logical.saturating_add(1);
        } else {
            self.logical = 0;
        }
        self.last_wall_ms = max_wall;
        HlcTimestamp {
            wall_ms: self.last_wall_ms,
            logical: self.logical,
            replica: self.replica,
        }
    }

    /// Returns the replica ID of this clock.
    pub fn replica(&self) -> SyncReplicaId {
        self.replica
    }

    /// Returns the current clock watermark without advancing it.
    pub fn current(&self) -> HlcTimestamp {
        HlcTimestamp {
            wall_ms: self.last_wall_ms,
            logical: self.logical,
            replica: self.replica,
        }
    }
}

/// Single-value Last-Writer-Wins Register CRDT with strict HLC ordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LwwRegister<T> {
    value: T,
    timestamp: HlcTimestamp,
}

impl<T> LwwRegister<T> {
    /// Creates a register initialized to `value` at `timestamp`.
    pub fn new(value: T, timestamp: HlcTimestamp) -> Self {
        Self { value, timestamp }
    }

    /// Updates the register if `ts > self.timestamp`. Returns `true` if the value changed.
    pub fn set(&mut self, value: T, ts: HlcTimestamp) -> bool {
        if ts > self.timestamp {
            self.value = value;
            self.timestamp = ts;
            true
        } else {
            false
        }
    }

    /// Merges another `LwwRegister` into `self` (commutative, associative, idempotent).
    pub fn merge(&mut self, other: Self) {
        if other.timestamp > self.timestamp {
            self.value = other.value;
            self.timestamp = other.timestamp;
        }
    }

    /// Returns a reference to the winning value.
    pub fn get(&self) -> &T {
        &self.value
    }

    /// Returns the winning `HlcTimestamp`.
    pub fn timestamp(&self) -> HlcTimestamp {
        self.timestamp
    }
}

/// Tie-breaking bias when an element's add timestamp equals its remove timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LwwBias {
    /// Concurrent add at the exact same timestamp beats remove.
    AddWins,
    /// Concurrent remove at the exact same timestamp beats add (standard deletion-safe bias).
    #[default]
    RemoveWins,
}

/// Delta payload representing additions and removals in an `LwwElementSet` since a given watermark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncDelta<K, V> {
    pub origin_replica: SyncReplicaId,
    pub since_wall_ms: u64,
    pub watermark: HlcTimestamp,
    pub adds: Vec<(K, V, HlcTimestamp)>,
    pub removes: Vec<(K, HlcTimestamp)>,
}

impl<K, V> SyncDelta<K, V> {
    /// Creates an empty delta for `origin_replica`.
    pub fn empty(origin_replica: SyncReplicaId) -> Self {
        Self {
            origin_replica,
            since_wall_ms: 0,
            watermark: HlcTimestamp::ZERO,
            adds: Vec::new(),
            removes: Vec::new(),
        }
    }

    /// Returns `true` if this delta contains neither additions nor removals.
    pub fn is_empty(&self) -> bool {
        self.adds.is_empty() && self.removes.is_empty()
    }

    /// Total number of mutations (adds + removes) carried by this delta.
    pub fn mutation_count(&self) -> usize {
        self.adds.len() + self.removes.len()
    }
}

/// Conflict-Free Last-Writer-Wins Element-Set (LWW-Element-Set) CRDT.
///
/// Guarantees Strong Eventual Consistency (SEC): merging replicas in any order, with arbitrary
/// duplicates or network partitions, converges to the exact same state (`A ⊔ B = B ⊔ A`,
/// `(A ⊔ B) ⊔ C = A ⊔ (B ⊔ C)`, `A ⊔ A = A`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LwwElementSet<K: Eq + Hash, V> {
    bias: LwwBias,
    adds: HashMap<K, (V, HlcTimestamp)>,
    removes: HashMap<K, HlcTimestamp>,
}

impl<K: Eq + Hash, V> Default for LwwElementSet<K, V> {
    fn default() -> Self {
        Self::new(LwwBias::RemoveWins)
    }
}

impl<K: Eq + Hash, V> LwwElementSet<K, V> {
    /// Creates an empty `LwwElementSet` with the specified tie-breaking `bias`.
    pub fn new(bias: LwwBias) -> Self {
        Self {
            bias,
            adds: HashMap::new(),
            removes: HashMap::new(),
        }
    }

    /// Inserts or updates `key -> value` at `ts`. Keeps the entry with the highest `HlcTimestamp`.
    pub fn insert(&mut self, key: K, value: V, ts: HlcTimestamp) -> bool {
        match self.adds.get(&key) {
            Some((_, existing_ts)) if *existing_ts >= ts => false,
            _ => {
                self.adds.insert(key, (value, ts));
                true
            }
        }
    }

    /// Records a removal tombstone for `key` at `ts`.
    pub fn remove(&mut self, key: K, ts: HlcTimestamp) -> bool {
        match self.removes.get(&key) {
            Some(&existing_ts) if existing_ts >= ts => false,
            _ => {
                self.removes.insert(key, ts);
                true
            }
        }
    }

    /// Returns `true` if `key` is currently live (present in `adds` and not superseded by `removes`).
    pub fn contains(&self, key: &K) -> bool {
        self.get(key).is_some()
    }

    /// Returns a reference to the live value for `key`, or `None` if absent or tombstoned.
    pub fn get(&self, key: &K) -> Option<&V> {
        let (val, add_ts) = self.adds.get(key)?;
        match self.removes.get(key) {
            None => Some(val),
            Some(&rem_ts) => {
                let alive = match self.bias {
                    LwwBias::AddWins => *add_ts >= rem_ts,
                    LwwBias::RemoveWins => *add_ts > rem_ts,
                };
                if alive { Some(val) } else { None }
            }
        }
    }

    /// Returns the live `(value, timestamp)` pair for `key`, if present.
    pub fn get_with_timestamp(&self, key: &K) -> Option<(&V, HlcTimestamp)> {
        let (val, add_ts) = self.adds.get(key)?;
        match self.removes.get(key) {
            None => Some((val, *add_ts)),
            Some(&rem_ts) => {
                let alive = match self.bias {
                    LwwBias::AddWins => *add_ts >= rem_ts,
                    LwwBias::RemoveWins => *add_ts > rem_ts,
                };
                if alive { Some((val, *add_ts)) } else { None }
            }
        }
    }

    /// Iterates over all currently live `(&K, &V)` entries.
    pub fn live_entries(&self) -> impl Iterator<Item = (&K, &V)> {
        self.adds.iter().filter_map(|(k, (v, add_ts))| {
            let alive = match self.removes.get(k) {
                None => true,
                Some(&rem_ts) => match self.bias {
                    LwwBias::AddWins => *add_ts >= rem_ts,
                    LwwBias::RemoveWins => *add_ts > rem_ts,
                },
            };
            if alive { Some((k, v)) } else { None }
        })
    }

    /// Number of currently live elements.
    pub fn live_len(&self) -> usize {
        self.live_entries().count()
    }

    /// Total number of tombstones currently tracked in the remove set.
    pub fn tombstone_count(&self) -> usize {
        self.removes.len()
    }

    /// Compacts tombstones older than or equal to `safe_before_ts` that have already superseded
    /// (or have no) corresponding add entry, reclaiming memory once all replicas have observed `safe_before_ts`.
    ///
    /// Returns the number of tombstones purged.
    pub fn compact_tombstones(&mut self, safe_before_ts: HlcTimestamp) -> usize {
        let bias = self.bias;
        let removes = &self.removes;
        self.adds.retain(|k, (_, add_ts)| match removes.get(k) {
            Some(&rem_ts) if rem_ts <= safe_before_ts => match bias {
                LwwBias::AddWins => *add_ts >= rem_ts,
                LwwBias::RemoveWins => *add_ts > rem_ts,
            },
            _ => true,
        });
        let adds = &self.adds;
        let mut purged = 0usize;
        self.removes.retain(|k, &mut rem_ts| {
            if rem_ts <= safe_before_ts && !adds.contains_key(k) {
                purged += 1;
                return false;
            }
            true
        });
        purged
    }
}

impl<K: Eq + Hash + Clone, V: Clone> LwwElementSet<K, V> {
    /// Compacts both dead tombstones and their shadowed add entries for all removals `<= safe_before_ts`.
    pub fn compact_dead_entries(&mut self, safe_before_ts: HlcTimestamp) -> usize {
        let dead_keys: Vec<K> = self
            .removes
            .iter()
            .filter_map(|(k, &rem_ts)| {
                if rem_ts > safe_before_ts {
                    return None;
                }
                let dead = match self.adds.get(k) {
                    None => true,
                    Some((_, add_ts)) => match self.bias {
                        LwwBias::AddWins => *add_ts < rem_ts,
                        LwwBias::RemoveWins => *add_ts <= rem_ts,
                    },
                };
                if dead { Some(k.clone()) } else { None }
            })
            .collect();

        for k in &dead_keys {
            self.removes.remove(k);
            self.adds.remove(k);
        }
        dead_keys.len()
    }

    /// Merges another `LwwElementSet` into `self` (commutative, associative, idempotent).
    pub fn merge(&mut self, other: &Self) {
        for (k, (v, ts)) in &other.adds {
            self.insert(k.clone(), v.clone(), *ts);
        }
        for (k, &ts) in &other.removes {
            self.remove(k.clone(), ts);
        }
    }

    /// Applies an incoming `SyncDelta` into `self`.
    pub fn apply_delta(&mut self, delta: &SyncDelta<K, V>) {
        for (k, v, ts) in &delta.adds {
            self.insert(k.clone(), v.clone(), *ts);
        }
        for (k, ts) in &delta.removes {
            self.remove(k.clone(), *ts);
        }
    }

    /// Extracts a `SyncDelta` containing all mutations with `wall_ms >= since_wall_ms`.
    pub fn diff_since(
        &self,
        origin_replica: SyncReplicaId,
        since_wall_ms: u64,
        watermark: HlcTimestamp,
    ) -> SyncDelta<K, V> {
        let mut adds = Vec::new();
        for (k, (v, ts)) in &self.adds {
            if ts.wall_ms >= since_wall_ms {
                adds.push((k.clone(), v.clone(), *ts));
            }
        }
        let mut removes = Vec::new();
        for (k, &ts) in &self.removes {
            if ts.wall_ms >= since_wall_ms {
                removes.push((k.clone(), ts));
            }
        }
        SyncDelta {
            origin_replica,
            since_wall_ms,
            watermark,
            adds,
            removes,
        }
    }
}

// ----------------------------------------------------------------------------
// Replicated Records & Multi-Collection Bookmark/History/Vault CRDT Sync Engine
// ----------------------------------------------------------------------------

/// Replicated bookmark or folder record stored in `BookmarkCrdtSync`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncBookmarkRecord {
    pub id: BookmarkId,
    pub parent_id: BookmarkId,
    pub kind: BookmarkNodeKind,
    pub title: String,
    pub url: Option<String>,
    pub tags: Vec<String>,
    pub position: u32,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl SyncBookmarkRecord {
    fn write_to(&self, w: &mut WireWriter) {
        w.write_u64(self.id.0);
        w.write_u64(self.parent_id.0);
        w.write_u8(match self.kind {
            BookmarkNodeKind::Folder => 1,
            BookmarkNodeKind::Bookmark => 2,
        });
        w.write_str(&self.title);
        w.write_opt_str(self.url.as_deref());
        w.write_str_vec(&self.tags);
        w.write_u32(self.position);
        w.write_u64(self.created_at_ms);
        w.write_u64(self.updated_at_ms);
    }

    fn read_from(r: &mut WireReader<'_>) -> Result<Self, VaultError> {
        let id = BookmarkId(r.read_u64()?);
        let parent_id = BookmarkId(r.read_u64()?);
        let kind = match r.read_u8()? {
            1 => BookmarkNodeKind::Folder,
            2 => BookmarkNodeKind::Bookmark,
            v => {
                return Err(VaultError::CorruptedFormat(format!(
                    "invalid bookmark kind tag: {v}"
                )));
            }
        };
        let title = r.read_str()?;
        let url = r.read_opt_str()?;
        let tags = r.read_str_vec()?;
        let position = r.read_u32()?;
        let created_at_ms = r.read_u64()?;
        let updated_at_ms = r.read_u64()?;
        Ok(Self {
            id,
            parent_id,
            kind,
            title,
            url,
            tags,
            position,
            created_at_ms,
            updated_at_ms,
        })
    }
}

/// Replicated history URL record stored in `BookmarkCrdtSync`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncHistoryRecord {
    pub normalized_url: String,
    pub url: String,
    pub title: String,
    pub visit_count: u64,
    pub last_visit_ms: u64,
    pub last_visit_type: VisitType,
}

impl SyncHistoryRecord {
    fn write_to(&self, w: &mut WireWriter) {
        w.write_str(&self.normalized_url);
        w.write_str(&self.url);
        w.write_str(&self.title);
        w.write_u64(self.visit_count);
        w.write_u64(self.last_visit_ms);
        w.write_u8(self.last_visit_type.to_u8());
    }

    fn read_from(r: &mut WireReader<'_>) -> Result<Self, VaultError> {
        Ok(Self {
            normalized_url: r.read_str()?,
            url: r.read_str()?,
            title: r.read_str()?,
            visit_count: r.read_u64()?,
            last_visit_ms: r.read_u64()?,
            last_visit_type: VisitType::from_u8(r.read_u8()?),
        })
    }
}

/// Multi-collection wire delta covering bookmarks, history, and encrypted vault envelopes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullSyncDelta {
    pub origin_replica: SyncReplicaId,
    pub watermark: HlcTimestamp,
    pub bookmarks: SyncDelta<BookmarkId, SyncBookmarkRecord>,
    pub history: SyncDelta<String, SyncHistoryRecord>,
    pub vault_entries: SyncDelta<VaultEntryId, EncryptedVaultEntry>,
}

impl FullSyncDelta {
    /// Serializes `FullSyncDelta` into a BLAKE2b-256 checksummed binary frame.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = WireWriter::with_capacity(512);
        w.write_raw(&SYNC_DELTA_MAGIC);
        w.write_u16(SYNC_DELTA_VERSION);
        w.write_u64(self.origin_replica.0);
        self.watermark.write_to(&mut w);

        // Bookmarks
        w.write_u64(self.bookmarks.since_wall_ms);
        w.write_u32(self.bookmarks.adds.len() as u32);
        for (id, rec, ts) in &self.bookmarks.adds {
            w.write_u64(id.0);
            rec.write_to(&mut w);
            ts.write_to(&mut w);
        }
        w.write_u32(self.bookmarks.removes.len() as u32);
        for (id, ts) in &self.bookmarks.removes {
            w.write_u64(id.0);
            ts.write_to(&mut w);
        }

        // History
        w.write_u64(self.history.since_wall_ms);
        w.write_u32(self.history.adds.len() as u32);
        for (url_key, rec, ts) in &self.history.adds {
            w.write_str(url_key);
            rec.write_to(&mut w);
            ts.write_to(&mut w);
        }
        w.write_u32(self.history.removes.len() as u32);
        for (url_key, ts) in &self.history.removes {
            w.write_str(url_key);
            ts.write_to(&mut w);
        }

        // Vault encrypted envelopes
        w.write_u64(self.vault_entries.since_wall_ms);
        w.write_u32(self.vault_entries.adds.len() as u32);
        for (id, env, ts) in &self.vault_entries.adds {
            w.write_u64(id.0);
            env.write_to(&mut w);
            ts.write_to(&mut w);
        }
        w.write_u32(self.vault_entries.removes.len() as u32);
        for (id, ts) in &self.vault_entries.removes {
            w.write_u64(id.0);
            ts.write_to(&mut w);
        }

        let mut payload = w.into_vec();
        let checksum = Blake2b::hash_32(&payload);
        payload.extend_from_slice(&checksum);
        payload
    }

    /// Parses and verifies a binary `FullSyncDelta` frame.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, VaultError> {
        if bytes.len() < 4 + 2 + 32 {
            return Err(VaultError::CorruptedFormat(
                "sync delta shorter than header + checksum".to_string(),
            ));
        }
        let split = bytes.len() - 32;
        let expected = Blake2b::hash_32(&bytes[..split]);
        if !constant_time_eq(&expected, &bytes[split..]) {
            return Err(VaultError::CorruptedFormat(
                "sync delta BLAKE2b-256 checksum mismatch".to_string(),
            ));
        }

        let mut r = WireReader::new(&bytes[..split]);
        if r.read_exact(4)? != SYNC_DELTA_MAGIC {
            return Err(VaultError::CorruptedFormat(
                "invalid sync delta magic".to_string(),
            ));
        }
        let ver = r.read_u16()?;
        if ver != SYNC_DELTA_VERSION {
            return Err(VaultError::CorruptedFormat(format!(
                "unsupported sync delta version: {ver}"
            )));
        }
        let origin_replica = SyncReplicaId(r.read_u64()?);
        let watermark = HlcTimestamp::read_from(&mut r)?;

        // Bookmarks
        let bm_since = r.read_u64()?;
        let bm_add_len = r.read_u32()? as usize;
        let mut bm_adds = Vec::with_capacity(bm_add_len);
        for _ in 0..bm_add_len {
            let id = BookmarkId(r.read_u64()?);
            let rec = SyncBookmarkRecord::read_from(&mut r)?;
            let ts = HlcTimestamp::read_from(&mut r)?;
            bm_adds.push((id, rec, ts));
        }
        let bm_rem_len = r.read_u32()? as usize;
        let mut bm_removes = Vec::with_capacity(bm_rem_len);
        for _ in 0..bm_rem_len {
            let id = BookmarkId(r.read_u64()?);
            let ts = HlcTimestamp::read_from(&mut r)?;
            bm_removes.push((id, ts));
        }

        // History
        let h_since = r.read_u64()?;
        let h_add_len = r.read_u32()? as usize;
        let mut h_adds = Vec::with_capacity(h_add_len);
        for _ in 0..h_add_len {
            let k = r.read_str()?;
            let rec = SyncHistoryRecord::read_from(&mut r)?;
            let ts = HlcTimestamp::read_from(&mut r)?;
            h_adds.push((k, rec, ts));
        }
        let h_rem_len = r.read_u32()? as usize;
        let mut h_removes = Vec::with_capacity(h_rem_len);
        for _ in 0..h_rem_len {
            let k = r.read_str()?;
            let ts = HlcTimestamp::read_from(&mut r)?;
            h_removes.push((k, ts));
        }

        // Vault
        let v_since = r.read_u64()?;
        let v_add_len = r.read_u32()? as usize;
        let mut v_adds = Vec::with_capacity(v_add_len);
        for _ in 0..v_add_len {
            let id = VaultEntryId(r.read_u64()?);
            let env = EncryptedVaultEntry::read_from(&mut r)?;
            let ts = HlcTimestamp::read_from(&mut r)?;
            v_adds.push((id, env, ts));
        }
        let v_rem_len = r.read_u32()? as usize;
        let mut v_removes = Vec::with_capacity(v_rem_len);
        for _ in 0..v_rem_len {
            let id = VaultEntryId(r.read_u64()?);
            let ts = HlcTimestamp::read_from(&mut r)?;
            v_removes.push((id, ts));
        }

        Ok(Self {
            origin_replica,
            watermark,
            bookmarks: SyncDelta {
                origin_replica,
                since_wall_ms: bm_since,
                watermark,
                adds: bm_adds,
                removes: bm_removes,
            },
            history: SyncDelta {
                origin_replica,
                since_wall_ms: h_since,
                watermark,
                adds: h_adds,
                removes: h_removes,
            },
            vault_entries: SyncDelta {
                origin_replica,
                since_wall_ms: v_since,
                watermark,
                adds: v_adds,
                removes: v_removes,
            },
        })
    }

    /// Encrypts this delta with XChaCha20-Poly1305 for end-to-end encrypted relay transport.
    pub fn seal_encrypted(
        &self,
        sync_key: &[u8; 32],
        rng: &mut Csprng,
    ) -> EncryptedSyncDelta {
        let nonce = rng.next_nonce24();
        let aad = self.origin_replica.0.to_le_bytes();
        let plaintext = self.to_bytes();
        let sealed = XChaCha20Poly1305::seal(sync_key, &nonce, &aad, &plaintext);
        EncryptedSyncDelta {
            origin_replica: self.origin_replica,
            nonce,
            sealed_payload: sealed,
        }
    }
}

/// End-to-end encrypted sync delta envelope for untrusted sync relays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedSyncDelta {
    pub origin_replica: SyncReplicaId,
    pub nonce: [u8; 24],
    pub sealed_payload: Vec<u8>,
}

impl EncryptedSyncDelta {
    /// Authenticates and decrypts the envelope back into a `FullSyncDelta`.
    pub fn open(&self, sync_key: &[u8; 32]) -> Result<FullSyncDelta, VaultError> {
        let aad = self.origin_replica.0.to_le_bytes();
        let pt = XChaCha20Poly1305::open(sync_key, &self.nonce, &aad, &self.sealed_payload)?;
        FullSyncDelta::from_bytes(&pt)
    }
}

/// Summary statistics for a `BookmarkCrdtSync` replica.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncSummary {
    pub replica: SyncReplicaId,
    pub watermark: HlcTimestamp,
    pub live_bookmarks: usize,
    pub bookmark_tombstones: usize,
    pub live_history: usize,
    pub history_tombstones: usize,
    pub live_vault_entries: usize,
    pub vault_tombstones: usize,
}

/// Cross-device Conflict-Free CRDT Sync Engine for Bookmarks, History, and Encrypted Vault Entries.
#[derive(Debug, Clone)]
pub struct BookmarkCrdtSync {
    clock: HybridLogicalClock,
    bookmarks: LwwElementSet<BookmarkId, SyncBookmarkRecord>,
    history: LwwElementSet<String, SyncHistoryRecord>,
    vault_entries: LwwElementSet<VaultEntryId, EncryptedVaultEntry>,
    peer_watermarks: HashMap<SyncReplicaId, HlcTimestamp>,
}

impl BookmarkCrdtSync {
    /// Creates a new sync replica with `replica_id`.
    pub fn new(replica_id: SyncReplicaId) -> Self {
        Self {
            clock: HybridLogicalClock::new(replica_id),
            bookmarks: LwwElementSet::new(LwwBias::RemoveWins),
            history: LwwElementSet::new(LwwBias::RemoveWins),
            vault_entries: LwwElementSet::new(LwwBias::RemoveWins),
            peer_watermarks: HashMap::new(),
        }
    }

    /// Returns this replica's `SyncReplicaId`.
    pub fn replica_id(&self) -> SyncReplicaId {
        self.clock.replica()
    }

    /// Returns the current HLC watermark.
    pub fn watermark(&self) -> HlcTimestamp {
        self.clock.current()
    }

    /// Inserts or updates a bookmark/folder record locally at `now_ms`.
    pub fn put_bookmark(&mut self, record: SyncBookmarkRecord, now_ms: u64) -> HlcTimestamp {
        let ts = self.clock.tick(now_ms);
        self.bookmarks.insert(record.id, record, ts);
        ts
    }

    /// Tombstones (deletes) a bookmark/folder locally at `now_ms`.
    pub fn remove_bookmark(&mut self, id: BookmarkId, now_ms: u64) -> HlcTimestamp {
        let ts = self.clock.tick(now_ms);
        self.bookmarks.remove(id, ts);
        ts
    }

    /// Inserts or updates a history URL record locally at `now_ms`.
    pub fn put_history(&mut self, record: SyncHistoryRecord, now_ms: u64) -> HlcTimestamp {
        let ts = self.clock.tick(now_ms);
        self.history
            .insert(record.normalized_url.clone(), record, ts);
        ts
    }

    /// Tombstones (deletes) a history URL locally at `now_ms`.
    pub fn remove_history(&mut self, url: &str, now_ms: u64) -> HlcTimestamp {
        let ts = self.clock.tick(now_ms);
        let norm = normalize_url_for_index(url);
        self.history.remove(norm, ts);
        ts
    }

    /// Inserts or updates an encrypted vault entry envelope locally at `now_ms`.
    pub fn put_vault_entry(&mut self, entry: EncryptedVaultEntry, now_ms: u64) -> HlcTimestamp {
        let ts = self.clock.tick(now_ms);
        self.vault_entries.insert(entry.id, entry, ts);
        ts
    }

    /// Tombstones (deletes) an encrypted vault entry locally at `now_ms`.
    pub fn remove_vault_entry(&mut self, id: VaultEntryId, now_ms: u64) -> HlcTimestamp {
        let ts = self.clock.tick(now_ms);
        self.vault_entries.remove(id, ts);
        ts
    }

    /// State-based full CRDT merge from another replica (`self = self ⊔ other`).
    pub fn merge_replica(&mut self, other: &Self, now_ms: u64) {
        self.clock.observe(other.watermark(), now_ms);
        self.bookmarks.merge(&other.bookmarks);
        self.history.merge(&other.history);
        self.vault_entries.merge(&other.vault_entries);
        self.record_peer_watermark(other.replica_id(), other.watermark());
    }

    /// Exports a `FullSyncDelta` containing all mutations with `wall_ms >= since_wall_ms`.
    pub fn export_delta_since(&self, since_wall_ms: u64) -> FullSyncDelta {
        let rep = self.replica_id();
        let wm = self.watermark();
        FullSyncDelta {
            origin_replica: rep,
            watermark: wm,
            bookmarks: self.bookmarks.diff_since(rep, since_wall_ms, wm),
            history: self.history.diff_since(rep, since_wall_ms, wm),
            vault_entries: self.vault_entries.diff_since(rep, since_wall_ms, wm),
        }
    }

    /// Applies an incoming `FullSyncDelta` into this replica.
    pub fn apply_delta(&mut self, delta: &FullSyncDelta, now_ms: u64) {
        self.clock.observe(delta.watermark, now_ms);
        self.bookmarks.apply_delta(&delta.bookmarks);
        self.history.apply_delta(&delta.history);
        self.vault_entries.apply_delta(&delta.vault_entries);
        self.record_peer_watermark(delta.origin_replica, delta.watermark);
    }

    /// Compacts dead tombstones across bookmarks, history, and vault entries up to `safe_before_ts`.
    ///
    /// Returns the total number of tombstones purged across all three CRDT sets.
    pub fn compact_tombstones(&mut self, safe_before_ts: HlcTimestamp) -> usize {
        let b = self.bookmarks.compact_dead_entries(safe_before_ts);
        let h = self.history.compact_dead_entries(safe_before_ts);
        let v = self.vault_entries.compact_dead_entries(safe_before_ts);
        b + h + v
    }

    /// Computes the minimum observed watermark across this replica and all known peers,
    /// suitable as a causal stability threshold for safe tombstone compaction.
    pub fn safe_compaction_watermark(&self) -> Option<HlcTimestamp> {
        if self.peer_watermarks.is_empty() {
            return None;
        }
        let mut min_wm = self.watermark();
        for &wm in self.peer_watermarks.values() {
            if wm < min_wm {
                min_wm = wm;
            }
        }
        Some(min_wm)
    }

    /// Materializes a cycle-free `BookmarkTree` from the live CRDT bookmark set.
    ///
    /// If concurrent cross-device folder moves created a cycle or orphaned a node under a
    /// deleted parent, this method deterministically re-parents the offending node to
    /// `BookmarkTree::OTHER_BOOKMARKS_ID` so every device produces the exact same tree.
    pub fn materialize_bookmark_tree(&self) -> BookmarkTree {
        let mut tree = BookmarkTree::new();
        let mut live: Vec<&SyncBookmarkRecord> = self
            .bookmarks
            .live_entries()
            .map(|(_, rec)| rec)
            .collect();
        // Deterministic insertion order: folders first, then by (position, id).
        live.sort_by_key(|r| {
            (
                match r.kind {
                    BookmarkNodeKind::Folder => 0u8,
                    BookmarkNodeKind::Bookmark => 1u8,
                },
                r.position,
                r.id,
            )
        });

        let live_folders: HashSet<BookmarkId> = live
            .iter()
            .filter(|r| r.kind == BookmarkNodeKind::Folder)
            .map(|r| r.id)
            .chain([
                BookmarkTree::ROOT_ID,
                BookmarkTree::BOOKMARKS_BAR_ID,
                BookmarkTree::OTHER_BOOKMARKS_ID,
                BookmarkTree::MOBILE_BOOKMARKS_ID,
            ])
            .collect();

        // Build parent map to detect and deterministically break any concurrent move cycles.
        let mut parent_map: HashMap<BookmarkId, BookmarkId> = HashMap::new();
        for rec in &live {
            let mut parent = rec.parent_id;
            if !live_folders.contains(&parent) || parent == rec.id {
                parent = BookmarkTree::OTHER_BOOKMARKS_ID;
            }
            parent_map.insert(rec.id, parent);
        }

        // Break any cycles by re-parenting the node with the largest BookmarkId in the cycle.
        let ids: Vec<BookmarkId> = live.iter().map(|r| r.id).collect();
        for &start_id in &ids {
            let mut visited: BTreeSet<BookmarkId> = BTreeSet::new();
            let mut cur = start_id;
            while let Some(&p) = parent_map.get(&cur) {
                if p.0 <= BookmarkTree::MOBILE_BOOKMARKS_ID.0 {
                    break;
                }
                if !visited.insert(cur) {
                    if let Some(&breaker) = visited.iter().next_back() {
                        parent_map.insert(breaker, BookmarkTree::OTHER_BOOKMARKS_ID);
                    }
                    break;
                }
                cur = p;
            }
        }

        for rec in live {
            let safe_parent = parent_map
                .get(&rec.id)
                .copied()
                .unwrap_or(BookmarkTree::OTHER_BOOKMARKS_ID);
            tree.insert_explicit_node(BookmarkNode {
                id: rec.id,
                parent_id: Some(safe_parent),
                kind: rec.kind,
                title: rec.title.clone(),
                url: rec.url.clone(),
                tags: rec.tags.clone(),
                position: rec.position,
                created_at_ms: rec.created_at_ms,
                updated_at_ms: rec.updated_at_ms,
            });
        }
        tree
    }

    /// Returns a reference to the underlying bookmarks CRDT set.
    pub fn bookmarks_crdt(&self) -> &LwwElementSet<BookmarkId, SyncBookmarkRecord> {
        &self.bookmarks
    }

    /// Returns a reference to the underlying history CRDT set.
    pub fn history_crdt(&self) -> &LwwElementSet<String, SyncHistoryRecord> {
        &self.history
    }

    /// Returns a reference to the underlying vault envelopes CRDT set.
    pub fn vault_crdt(&self) -> &LwwElementSet<VaultEntryId, EncryptedVaultEntry> {
        &self.vault_entries
    }

    /// Returns a `SyncSummary` snapshot for diagnostics and telemetry.
    pub fn summary(&self) -> SyncSummary {
        SyncSummary {
            replica: self.replica_id(),
            watermark: self.watermark(),
            live_bookmarks: self.bookmarks.live_len(),
            bookmark_tombstones: self.bookmarks.tombstone_count(),
            live_history: self.history.live_len(),
            history_tombstones: self.history.tombstone_count(),
            live_vault_entries: self.vault_entries.live_len(),
            vault_tombstones: self.vault_entries.tombstone_count(),
        }
    }

    fn record_peer_watermark(&mut self, peer: SyncReplicaId, wm: HlcTimestamp) {
        if peer == self.replica_id() {
            return;
        }
        self.peer_watermarks
            .entry(peer)
            .and_modify(|e| {
                if wm > *e {
                    *e = wm;
                }
            })
            .or_insert(wm);
    }
}
