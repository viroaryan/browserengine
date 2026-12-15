//! Production WebRTC Media Transport Stack for `nirvana_net`.
//!
//! Pure-Rust (`#![forbid(unsafe_code)]`) implementation of the core WebRTC
//! transport protocols:
//! - RFC 8489 STUN wire codec (XOR-MAPPED-ADDRESS IPv4/IPv6, HMAC-SHA1
//!   MESSAGE-INTEGRITY, CRC-32 FINGERPRINT)
//! - RFC 8445 ICE agent (candidate/pair priority, connectivity checks,
//!   role conflict tie-breaking, regular/aggressive nomination, RFC 7675
//!   consent freshness)
//! - RFC 8866 / RFC 3264 SDP parser, serializer, and offer/answer negotiator
//! - RFC 6347 DTLS 1.2 record framing, handshake state machine, and
//!   RFC 5764/5705 SRTP key exporter
//! - RFC 3711 SRTP/SRTCP (AES-128-CTR + HMAC-SHA1-80/32, key derivation,
//!   ROC estimation, 64-packet anti-replay window) and RFC 3550/4585/5104
//!   RTP/RTCP (SR, RR, SDES, BYE, NACK, PLI, FIR, REMB)
//! - RFC 4960 / RFC 3758 SCTP association and RFC 8831/8832 `RTCDataChannel`
//!   (DCEP OPEN/ACK, ordered/unordered, reliable/partial-reliable, SACK,
//!   FORWARD-TSN, `bufferedAmount` flow control)
//! - RFC 7983 packet demultiplexer and unified `WebRtcTransport` session.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

// ============================================================================
// Errors
// ============================================================================

/// Unified error type for the WebRTC media transport stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebRtcError {
    /// Input buffer is too short to parse the expected header or field.
    BufferTooShort { expected: usize, actual: usize },
    /// Wire framing or magic cookie validation failed.
    InvalidFraming(String),
    /// STUN message integrity (HMAC-SHA1) verification failed.
    StunIntegrityMismatch,
    /// STUN CRC-32 fingerprint verification failed.
    StunFingerprintMismatch,
    /// STUN attribute malformed or unsupported.
    StunInvalidAttribute(String),
    /// ICE state or credential error.
    IceError(String),
    /// SDP syntax or negotiation error.
    SdpError(String),
    /// DTLS framing, handshake, or certificate fingerprint error.
    DtlsError(String),
    /// SRTP/SRTCP authentication tag mismatch.
    SrtpAuthFailed,
    /// SRTP/SRTCP anti-replay window rejected a duplicate or overly old packet.
    SrtpReplayRejected { index: u64 },
    /// SRTP/SRTCP malformed packet or invalid key material.
    SrtpError(String),
    /// RTP or RTCP packet parse/encode error.
    RtpError(String),
    /// SCTP checksum mismatch (CRC-32C).
    SctpChecksumMismatch,
    /// SCTP framing, verification tag, or association state error.
    SctpError(String),
    /// DataChannel protocol or state error.
    DataChannelError(String),
}

impl fmt::Display for WebRtcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferTooShort { expected, actual } => {
                write!(f, "buffer too short: expected at least {expected} bytes, got {actual}")
            }
            Self::InvalidFraming(msg) => write!(f, "invalid framing: {msg}"),
            Self::StunIntegrityMismatch => write!(f, "STUN MESSAGE-INTEGRITY HMAC-SHA1 mismatch"),
            Self::StunFingerprintMismatch => write!(f, "STUN FINGERPRINT CRC-32 mismatch"),
            Self::StunInvalidAttribute(msg) => write!(f, "invalid STUN attribute: {msg}"),
            Self::IceError(msg) => write!(f, "ICE error: {msg}"),
            Self::SdpError(msg) => write!(f, "SDP error: {msg}"),
            Self::DtlsError(msg) => write!(f, "DTLS error: {msg}"),
            Self::SrtpAuthFailed => write!(f, "SRTP/SRTCP authentication tag mismatch"),
            Self::SrtpReplayRejected { index } => {
                write!(f, "SRTP/SRTCP replay rejected for packet index {index}")
            }
            Self::SrtpError(msg) => write!(f, "SRTP error: {msg}"),
            Self::RtpError(msg) => write!(f, "RTP/RTCP error: {msg}"),
            Self::SctpChecksumMismatch => write!(f, "SCTP CRC-32C checksum mismatch"),
            Self::SctpError(msg) => write!(f, "SCTP error: {msg}"),
            Self::DataChannelError(msg) => write!(f, "RTCDataChannel error: {msg}"),
        }
    }
}

impl std::error::Error for WebRtcError {}

// ============================================================================
// Pure-Rust Cryptographic & Checksum Primitives
// ============================================================================

/// Constant-time byte slice equality comparison.
#[must_use]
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

/// Deterministic PRNG (XorShift64*) for transaction IDs, tie-breakers, SSRCs,
/// and verification tags without external dependencies.
#[derive(Debug, Clone)]
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    /// Create a new PRNG with the given non-zero seed (zero is remapped).
    #[must_use]
    pub fn new(seed: u64) -> Self {
        let s = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        Self { state: s }
    }

    /// Generate the next 64-bit pseudorandom integer.
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Generate the next 32-bit pseudorandom integer.
    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    /// Fill `buf` with pseudorandom bytes.
    pub fn fill_bytes(&mut self, buf: &mut [u8]) {
        let mut offset = 0;
        while offset < buf.len() {
            let val = self.next_u64().to_be_bytes();
            let take = (buf.len() - offset).min(8);
            buf[offset..offset + take].copy_from_slice(&val[..take]);
            offset += take;
        }
    }

    /// Generate a 12-byte STUN transaction ID.
    pub fn next_transaction_id(&mut self) -> [u8; 12] {
        let mut id = [0u8; 12];
        self.fill_bytes(&mut id);
        id
    }
}

/// Pure-Rust SHA-1 (FIPS 180-4) incremental hasher.
#[derive(Debug, Clone)]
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
    /// Initialize a new SHA-1 context.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: [
                0x6745_2301,
                0xEFCD_AB89,
                0x98BA_DCFE,
                0x1032_5476,
                0xC3D2_E1F0,
            ],
            buffer: [0u8; 64],
            buffer_len: 0,
            total_bits: 0,
        }
    }

    /// Feed bytes into the SHA-1 state.
    pub fn update(&mut self, data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        let mut offset = 0;

        if self.buffer_len > 0 {
            let space = 64 - self.buffer_len;
            let take = data.len().min(space);
            self.buffer[self.buffer_len..self.buffer_len + take]
                .copy_from_slice(&data[..take]);
            self.buffer_len += take;
            offset += take;
            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }

        while offset + 64 <= data.len() {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[offset..offset + 64]);
            self.compress(&block);
            offset += 64;
        }

        if offset < data.len() {
            let rem = data.len() - offset;
            self.buffer[..rem].copy_from_slice(&data[offset..]);
            self.buffer_len = rem;
        }
    }

    /// Finalize and return the 20-byte SHA-1 digest.
    #[must_use]
    pub fn finalize(mut self) -> [u8; 20] {
        let bit_len = self.total_bits;
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;

        if self.buffer_len > 56 {
            for b in &mut self.buffer[self.buffer_len..64] {
                *b = 0;
            }
            let block = self.buffer;
            self.compress(&block);
            self.buffer_len = 0;
        }

        for b in &mut self.buffer[self.buffer_len..56] {
            *b = 0;
        }
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);

        let mut out = [0u8; 20];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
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

        let mut a = self.state[0];
        let mut b = self.state[1];
        let mut c = self.state[2];
        let mut d = self.state[3];
        let mut e = self.state[4];

        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC_u32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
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

/// Compute one-shot SHA-1 digest.
#[must_use]
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h = Sha1::new();
    h.update(data);
    h.finalize()
}

/// Compute HMAC-SHA1 (RFC 2104) returning the full 20-byte MAC.
#[must_use]
pub fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let digest = sha1(key);
        key_block[..20].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5Cu8; 64];
    for i in 0..64 {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha1::new();
    inner.update(&ipad);
    inner.update(data);
    let inner_digest = inner.finalize();

    let mut outer = Sha1::new();
    outer.update(&opad);
    outer.update(&inner_digest);
    outer.finalize()
}

/// Compute truncated HMAC-SHA1-80 (10 bytes, RFC 3711 default SRTP auth tag).
#[must_use]
pub fn hmac_sha1_80(key: &[u8], data: &[u8]) -> [u8; 10] {
    let full = hmac_sha1(key, data);
    let mut out = [0u8; 10];
    out.copy_from_slice(&full[..10]);
    out
}

/// Compute truncated HMAC-SHA1-32 (4 bytes, RFC 3711 short SRTP auth tag).
#[must_use]
pub fn hmac_sha1_32(key: &[u8], data: &[u8]) -> [u8; 4] {
    let full = hmac_sha1(key, data);
    let mut out = [0u8; 4];
    out.copy_from_slice(&full[..4]);
    out
}

/// Pure-Rust SHA-256 (FIPS 180-4) incremental hasher.
#[derive(Debug, Clone)]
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

const SHA256_K: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4,
    0xab1c_5ed5, 0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe,
    0x9bdc_06a7, 0xc19b_f174, 0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f,
    0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da, 0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
    0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967, 0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc,
    0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85, 0xa2bf_e8a1, 0xa81a_664b,
    0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070, 0x19a4_c116,
    0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7,
    0xc671_78f2,
];

impl Sha256 {
    /// Initialize a new SHA-256 context.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buffer: [0u8; 64],
            buffer_len: 0,
            total_bits: 0,
        }
    }

    /// Feed bytes into the SHA-256 state.
    pub fn update(&mut self, data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        let mut offset = 0;

        if self.buffer_len > 0 {
            let space = 64 - self.buffer_len;
            let take = data.len().min(space);
            self.buffer[self.buffer_len..self.buffer_len + take]
                .copy_from_slice(&data[..take]);
            self.buffer_len += take;
            offset += take;
            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }

        while offset + 64 <= data.len() {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[offset..offset + 64]);
            self.compress(&block);
            offset += 64;
        }

        if offset < data.len() {
            let rem = data.len() - offset;
            self.buffer[..rem].copy_from_slice(&data[offset..]);
            self.buffer_len = rem;
        }
    }

    /// Finalize and return the 32-byte SHA-256 digest.
    #[must_use]
    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_bits;
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;

        if self.buffer_len > 56 {
            for b in &mut self.buffer[self.buffer_len..64] {
                *b = 0;
            }
            let block = self.buffer;
            self.compress(&block);
            self.buffer_len = 0;
        }

        for b in &mut self.buffer[self.buffer_len..56] {
            *b = 0;
        }
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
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

/// Compute one-shot SHA-256 digest.
#[must_use]
pub fn webrtc_sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize()
}

/// Compute HMAC-SHA256 (RFC 2104).
#[must_use]
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let digest = webrtc_sha256(key);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5Cu8; 64];
    for i in 0..64 {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(data);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_digest);
    outer.finalize()
}

/// TLS 1.2 PRF (RFC 5246 §5) using P_SHA256 for DTLS key derivation and
/// RFC 5705 `EXTRACTOR-dtls_srtp` keying material export.
#[must_use]
pub fn tls12_prf_sha256(secret: &[u8], label: &[u8], seed: &[u8], out_len: usize) -> Vec<u8> {
    let mut full_seed = Vec::with_capacity(label.len() + seed.len());
    full_seed.extend_from_slice(label);
    full_seed.extend_from_slice(seed);

    let mut result = Vec::with_capacity(out_len);
    let mut a = hmac_sha256(secret, &full_seed);

    while result.len() < out_len {
        let mut input = Vec::with_capacity(32 + full_seed.len());
        input.extend_from_slice(&a);
        input.extend_from_slice(&full_seed);
        let p = hmac_sha256(secret, &input);
        let take = (out_len - result.len()).min(32);
        result.extend_from_slice(&p[..take]);
        a = hmac_sha256(secret, &a);
    }
    result
}

/// Compute IEEE 802.3 CRC-32 (used by RFC 8489 STUN FINGERPRINT).
#[must_use]
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Compute Castagnoli CRC-32C (used by RFC 4960 SCTP packets).
#[must_use]
pub fn crc32c_castagnoli(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0x82F6_3B78;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

// Pure-Rust AES-128 (FIPS 197) for RFC 3711 SRTP/SRTCP AES-CM encryption & PRF.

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

const AES_RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

/// Pure-Rust AES-128 block cipher (encryption path for CTR mode and PRF).
#[derive(Debug, Clone)]
pub struct Aes128 {
    round_keys: [[u8; 16]; 11],
}

impl Aes128 {
    /// Expand a 16-byte AES-128 key into 11 round keys.
    #[must_use]
    pub fn new(key: &[u8; 16]) -> Self {
        let mut w = [[0u8; 4]; 44];
        for i in 0..4 {
            w[i] = [key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]];
        }
        for i in 4..44 {
            let mut temp = w[i - 1];
            if i % 4 == 0 {
                temp = [
                    AES_SBOX[temp[1] as usize] ^ AES_RCON[(i / 4) - 1],
                    AES_SBOX[temp[2] as usize],
                    AES_SBOX[temp[3] as usize],
                    AES_SBOX[temp[0] as usize],
                ];
            }
            for j in 0..4 {
                w[i][j] = w[i - 4][j] ^ temp[j];
            }
        }
        let mut round_keys = [[0u8; 16]; 11];
        for r in 0..11 {
            for c in 0..4 {
                round_keys[r][4 * c..4 * c + 4].copy_from_slice(&w[4 * r + c]);
            }
        }
        Self { round_keys }
    }

    /// Encrypt a single 16-byte block in place.
    pub fn encrypt_block(&self, block: &mut [u8; 16]) {
        Self::add_round_key(block, &self.round_keys[0]);
        for round in 1..10 {
            Self::sub_bytes(block);
            Self::shift_rows(block);
            Self::mix_columns(block);
            Self::add_round_key(block, &self.round_keys[round]);
        }
        Self::sub_bytes(block);
        Self::shift_rows(block);
        Self::add_round_key(block, &self.round_keys[10]);
    }

    fn add_round_key(state: &mut [u8; 16], rk: &[u8; 16]) {
        for i in 0..16 {
            state[i] ^= rk[i];
        }
    }

    fn sub_bytes(state: &mut [u8; 16]) {
        for byte in state.iter_mut() {
            *byte = AES_SBOX[*byte as usize];
        }
    }

    fn shift_rows(s: &mut [u8; 16]) {
        // Column-major layout: index = 4 * col + row
        let t1 = s[1];
        s[1] = s[5];
        s[5] = s[9];
        s[9] = s[13];
        s[13] = t1;

        s.swap(2, 10);
        s.swap(6, 14);

        let t3 = s[15];
        s[15] = s[11];
        s[11] = s[7];
        s[7] = s[3];
        s[3] = t3;
    }

    fn xtime(a: u8) -> u8 {
        if (a & 0x80) != 0 {
            (a << 1) ^ 0x1b
        } else {
            a << 1
        }
    }

    fn mix_columns(s: &mut [u8; 16]) {
        for c in 0..4 {
            let i = c * 4;
            let a0 = s[i];
            let a1 = s[i + 1];
            let a2 = s[i + 2];
            let a3 = s[i + 3];
            let t = a0 ^ a1 ^ a2 ^ a3;
            s[i] = a0 ^ t ^ Self::xtime(a0 ^ a1);
            s[i + 1] = a1 ^ t ^ Self::xtime(a1 ^ a2);
            s[i + 2] = a2 ^ t ^ Self::xtime(a2 ^ a3);
            s[i + 3] = a3 ^ t ^ Self::xtime(a3 ^ a0);
        }
    }
}

/// Apply AES-128-CTR keystream XOR to `data` starting at 128-bit big-endian `iv`.
pub fn aes128_ctr_xor(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    let cipher = Aes128::new(key);
    let mut counter = u128::from_be_bytes(*iv);
    let mut offset = 0;
    while offset < data.len() {
        let mut keystream = counter.to_be_bytes();
        cipher.encrypt_block(&mut keystream);
        let take = (data.len() - offset).min(16);
        for i in 0..take {
            data[offset + i] ^= keystream[i];
        }
        counter = counter.wrapping_add(1);
        offset += take;
    }
}

// ============================================================================
// Section 1: RFC 8489 STUN Wire Codec
// ============================================================================

/// RFC 8489 STUN fixed magic cookie (`0x2112A442`).
pub const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
/// RFC 8489 STUN FINGERPRINT XOR constant (`0x5354554E`, ASCII `"STUN"`).
pub const STUN_FINGERPRINT_XOR: u32 = 0x5354_554E;
/// Fixed STUN message header length in bytes.
pub const STUN_HEADER_LEN: usize = 20;

// STUN attribute type constants (RFC 8489 & RFC 8445).
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_USERNAME: u16 = 0x0006;
const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
const ATTR_ERROR_CODE: u16 = 0x0009;
const ATTR_UNKNOWN_ATTRIBUTES: u16 = 0x000A;
const ATTR_REALM: u16 = 0x0014;
const ATTR_NONCE: u16 = 0x0015;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const ATTR_PRIORITY: u16 = 0x0024;
const ATTR_USE_CANDIDATE: u16 = 0x0025;
const ATTR_SOFTWARE: u16 = 0x8022;
const ATTR_ALTERNATE_SERVER: u16 = 0x8023;
const ATTR_FINGERPRINT: u16 = 0x8028;
const ATTR_ICE_CONTROLLED: u16 = 0x8029;
const ATTR_ICE_CONTROLLING: u16 = 0x802A;

/// RFC 8489 STUN message class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StunClass {
    /// Request (`0b00`).
    Request,
    /// Indication (`0b01`).
    Indication,
    /// Success response (`0b10`).
    SuccessResponse,
    /// Error response (`0b11`).
    ErrorResponse,
}

impl StunClass {
    fn from_message_type(msg_type: u16) -> Self {
        let c0 = (msg_type >> 4) & 1;
        let c1 = (msg_type >> 8) & 1;
        match (c1 << 1) | c0 {
            0b00 => Self::Request,
            0b01 => Self::Indication,
            0b10 => Self::SuccessResponse,
            _ => Self::ErrorResponse,
        }
    }

    fn to_type_bits(self) -> u16 {
        let bits: u16 = match self {
            Self::Request => 0b00,
            Self::Indication => 0b01,
            Self::SuccessResponse => 0b10,
            Self::ErrorResponse => 0b11,
        };
        let c0 = bits & 1;
        let c1 = (bits >> 1) & 1;
        (c0 << 4) | (c1 << 8)
    }
}

/// RFC 8489 STUN / TURN method identifier (12-bit value).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StunMethod {
    /// Binding method (`0x001`).
    Binding,
    /// TURN Allocate (`0x003`).
    Allocate,
    /// TURN Refresh (`0x004`).
    Refresh,
    /// TURN Send (`0x006`).
    Send,
    /// TURN Data (`0x007`).
    Data,
    /// TURN CreatePermission (`0x008`).
    CreatePermission,
    /// TURN ChannelBind (`0x009`).
    ChannelBind,
    /// Custom or unknown 12-bit method.
    Unknown(u16),
}

impl StunMethod {
    /// Decode 12-bit method from a 16-bit STUN message type.
    #[must_use]
    pub fn from_message_type(msg_type: u16) -> Self {
        let m0_3 = msg_type & 0x000F;
        let m4_6 = (msg_type & 0x00E0) >> 1;
        let m7_11 = (msg_type & 0x3E00) >> 2;
        Self::from_raw(m0_3 | m4_6 | m7_11)
    }

    /// Convert raw 12-bit method integer to `StunMethod`.
    #[must_use]
    pub fn from_raw(raw: u16) -> Self {
        match raw & 0x0FFF {
            0x001 => Self::Binding,
            0x003 => Self::Allocate,
            0x004 => Self::Refresh,
            0x006 => Self::Send,
            0x007 => Self::Data,
            0x008 => Self::CreatePermission,
            0x009 => Self::ChannelBind,
            other => Self::Unknown(other),
        }
    }

    /// Return raw 12-bit method integer.
    #[must_use]
    pub fn as_raw(self) -> u16 {
        match self {
            Self::Binding => 0x001,
            Self::Allocate => 0x003,
            Self::Refresh => 0x004,
            Self::Send => 0x006,
            Self::Data => 0x007,
            Self::CreatePermission => 0x008,
            Self::ChannelBind => 0x009,
            Self::Unknown(v) => v & 0x0FFF,
        }
    }

    fn to_type_bits(self) -> u16 {
        let raw = self.as_raw();
        let m0_3 = raw & 0x000F;
        let m4_6 = (raw & 0x0070) << 1;
        let m7_11 = (raw & 0x0F80) << 2;
        m0_3 | m4_6 | m7_11
    }
}

/// RFC 8489 `XOR-MAPPED-ADDRESS` attribute value (IPv4 and IPv6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct XorMappedAddress {
    /// De-obfuscated socket address.
    pub addr: SocketAddr,
}

impl XorMappedAddress {
    /// Create a new `XorMappedAddress`.
    #[must_use]
    pub fn new(addr: SocketAddr) -> Self {
        Self { addr }
    }

    /// Encode with magic cookie and transaction ID obfuscation.
    #[must_use]
    pub fn encode(&self, tx_id: &[u8; 12]) -> Vec<u8> {
        let magic_bytes = STUN_MAGIC_COOKIE.to_be_bytes();
        let xport = self.addr.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
        match self.addr.ip() {
            IpAddr::V4(v4) => {
                let mut out = Vec::with_capacity(8);
                out.push(0x00);
                out.push(0x01); // IPv4 family
                out.extend_from_slice(&xport.to_be_bytes());
                let octets = v4.octets();
                for i in 0..4 {
                    out.push(octets[i] ^ magic_bytes[i]);
                }
                out
            }
            IpAddr::V6(v6) => {
                let mut out = Vec::with_capacity(20);
                out.push(0x00);
                out.push(0x02); // IPv6 family
                out.extend_from_slice(&xport.to_be_bytes());
                let octets = v6.octets();
                for i in 0..4 {
                    out.push(octets[i] ^ magic_bytes[i]);
                }
                for i in 0..12 {
                    out.push(octets[4 + i] ^ tx_id[i]);
                }
                out
            }
        }
    }

    /// Decode an obfuscated `XOR-MAPPED-ADDRESS` value.
    pub fn decode(bytes: &[u8], tx_id: &[u8; 12]) -> Result<Self, WebRtcError> {
        if bytes.len() < 4 {
            return Err(WebRtcError::StunInvalidAttribute(
                "XOR-MAPPED-ADDRESS shorter than 4 bytes".into(),
            ));
        }
        let family = bytes[1];
        let xport = u16::from_be_bytes([bytes[2], bytes[3]]);
        let port = xport ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
        let magic_bytes = STUN_MAGIC_COOKIE.to_be_bytes();

        match family {
            0x01 => {
                if bytes.len() != 8 {
                    return Err(WebRtcError::StunInvalidAttribute(format!(
                        "XOR-MAPPED-ADDRESS IPv4 expected 8 bytes, got {}",
                        bytes.len()
                    )));
                }
                let mut octets = [0u8; 4];
                for i in 0..4 {
                    octets[i] = bytes[4 + i] ^ magic_bytes[i];
                }
                Ok(Self {
                    addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::from(octets)), port),
                })
            }
            0x02 => {
                if bytes.len() != 20 {
                    return Err(WebRtcError::StunInvalidAttribute(format!(
                        "XOR-MAPPED-ADDRESS IPv6 expected 20 bytes, got {}",
                        bytes.len()
                    )));
                }
                let mut octets = [0u8; 16];
                for i in 0..4 {
                    octets[i] = bytes[4 + i] ^ magic_bytes[i];
                }
                for i in 0..12 {
                    octets[4 + i] = bytes[8 + i] ^ tx_id[i];
                }
                Ok(Self {
                    addr: SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port),
                })
            }
            other => Err(WebRtcError::StunInvalidAttribute(format!(
                "unsupported XOR-MAPPED-ADDRESS family 0x{other:02x}"
            ))),
        }
    }
}

fn encode_plain_socket_addr(addr: SocketAddr) -> Vec<u8> {
    match addr.ip() {
        IpAddr::V4(v4) => {
            let mut out = Vec::with_capacity(8);
            out.push(0x00);
            out.push(0x01);
            out.extend_from_slice(&addr.port().to_be_bytes());
            out.extend_from_slice(&v4.octets());
            out
        }
        IpAddr::V6(v6) => {
            let mut out = Vec::with_capacity(20);
            out.push(0x00);
            out.push(0x02);
            out.extend_from_slice(&addr.port().to_be_bytes());
            out.extend_from_slice(&v6.octets());
            out
        }
    }
}

fn decode_plain_socket_addr(bytes: &[u8]) -> Result<SocketAddr, WebRtcError> {
    if bytes.len() < 4 {
        return Err(WebRtcError::StunInvalidAttribute(
            "MAPPED-ADDRESS shorter than 4 bytes".into(),
        ));
    }
    let family = bytes[1];
    let port = u16::from_be_bytes([bytes[2], bytes[3]]);
    match family {
        0x01 if bytes.len() == 8 => {
            let ip = Ipv4Addr::new(bytes[4], bytes[5], bytes[6], bytes[7]);
            Ok(SocketAddr::new(IpAddr::V4(ip), port))
        }
        0x02 if bytes.len() == 20 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&bytes[4..20]);
            Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => Err(WebRtcError::StunInvalidAttribute(format!(
            "invalid MAPPED-ADDRESS family={family} len={}",
            bytes.len()
        ))),
    }
}

/// RFC 8489 `ERROR-CODE` attribute value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StunErrorCode {
    /// Numeric error code in range `300..=699`.
    pub code: u16,
    /// UTF-8 reason phrase.
    pub reason: String,
}

impl StunErrorCode {
    /// Construct a validated error code.
    pub fn new(code: u16, reason: impl Into<String>) -> Result<Self, WebRtcError> {
        let class = code / 100;
        let number = code % 100;
        if !(3..=6).contains(&class) || number > 99 {
            return Err(WebRtcError::StunInvalidAttribute(format!(
                "STUN error code {code} out of range 300..=699"
            )));
        }
        Ok(Self {
            code,
            reason: reason.into(),
        })
    }

    /// 400 Bad Request.
    #[must_use]
    pub fn bad_request() -> Self {
        Self {
            code: 400,
            reason: "Bad Request".into(),
        }
    }

    /// 401 Unauthorized.
    #[must_use]
    pub fn unauthorized() -> Self {
        Self {
            code: 401,
            reason: "Unauthorized".into(),
        }
    }

    /// 420 Unknown Attribute.
    #[must_use]
    pub fn unknown_attribute() -> Self {
        Self {
            code: 420,
            reason: "Unknown Attribute".into(),
        }
    }

    /// 438 Stale Nonce.
    #[must_use]
    pub fn stale_nonce() -> Self {
        Self {
            code: 438,
            reason: "Stale Nonce".into(),
        }
    }

    /// 487 Role Conflict (RFC 8445 §16.1).
    #[must_use]
    pub fn role_conflict() -> Self {
        Self {
            code: 487,
            reason: "Role Conflict".into(),
        }
    }

    /// 500 Server Error.
    #[must_use]
    pub fn server_error() -> Self {
        Self {
            code: 500,
            reason: "Server Error".into(),
        }
    }

    /// Encode `ERROR-CODE` value bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let class = ((self.code / 100) as u8) & 0x07;
        let number = (self.code % 100) as u8;
        let mut out = Vec::with_capacity(4 + self.reason.len());
        out.push(0x00);
        out.push(0x00);
        out.push(class);
        out.push(number);
        out.extend_from_slice(self.reason.as_bytes());
        out
    }

    /// Decode `ERROR-CODE` value bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, WebRtcError> {
        if bytes.len() < 4 {
            return Err(WebRtcError::StunInvalidAttribute(
                "ERROR-CODE shorter than 4 bytes".into(),
            ));
        }
        let class = u16::from(bytes[2] & 0x07);
        let number = u16::from(bytes[3]);
        if !(3..=6).contains(&class) || number > 99 {
            return Err(WebRtcError::StunInvalidAttribute(format!(
                "invalid ERROR-CODE class={class} number={number}"
            )));
        }
        let reason = String::from_utf8(bytes[4..].to_vec()).map_err(|_| {
            WebRtcError::StunInvalidAttribute("ERROR-CODE reason is not valid UTF-8".into())
        })?;
        Ok(Self {
            code: class * 100 + number,
            reason,
        })
    }
}

/// RFC 8489 & RFC 8445 STUN attribute variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StunAttribute {
    /// `MAPPED-ADDRESS` (0x0001).
    MappedAddress(SocketAddr),
    /// `USERNAME` (0x0006).
    Username(String),
    /// `MESSAGE-INTEGRITY` (0x0008): 20-byte HMAC-SHA1.
    MessageIntegrity([u8; 20]),
    /// `ERROR-CODE` (0x0009).
    ErrorCode(StunErrorCode),
    /// `UNKNOWN-ATTRIBUTES` (0x000A).
    UnknownAttributes(Vec<u16>),
    /// `REALM` (0x0014).
    Realm(String),
    /// `NONCE` (0x0015).
    Nonce(String),
    /// `XOR-MAPPED-ADDRESS` (0x0020).
    XorMappedAddress(XorMappedAddress),
    /// ICE `PRIORITY` (0x0024).
    Priority(u32),
    /// ICE `USE-CANDIDATE` (0x0025).
    UseCandidate,
    /// `SOFTWARE` (0x8022).
    Software(String),
    /// `ALTERNATE-SERVER` (0x8023).
    AlternateServer(SocketAddr),
    /// `FINGERPRINT` (0x8028): CRC-32 XOR `0x5354554E`.
    Fingerprint(u32),
    /// ICE `ICE-CONTROLLED` (0x8029): 64-bit tie-breaker.
    IceControlled(u64),
    /// ICE `ICE-CONTROLLING` (0x802A): 64-bit tie-breaker.
    IceControlling(u64),
    /// Unrecognized or extension attribute preserved verbatim.
    Raw { attr_type: u16, value: Vec<u8> },
}

impl StunAttribute {
    /// Numeric 16-bit STUN attribute type code.
    #[must_use]
    pub fn attr_type(&self) -> u16 {
        match self {
            Self::MappedAddress(_) => ATTR_MAPPED_ADDRESS,
            Self::Username(_) => ATTR_USERNAME,
            Self::MessageIntegrity(_) => ATTR_MESSAGE_INTEGRITY,
            Self::ErrorCode(_) => ATTR_ERROR_CODE,
            Self::UnknownAttributes(_) => ATTR_UNKNOWN_ATTRIBUTES,
            Self::Realm(_) => ATTR_REALM,
            Self::Nonce(_) => ATTR_NONCE,
            Self::XorMappedAddress(_) => ATTR_XOR_MAPPED_ADDRESS,
            Self::Priority(_) => ATTR_PRIORITY,
            Self::UseCandidate => ATTR_USE_CANDIDATE,
            Self::Software(_) => ATTR_SOFTWARE,
            Self::AlternateServer(_) => ATTR_ALTERNATE_SERVER,
            Self::Fingerprint(_) => ATTR_FINGERPRINT,
            Self::IceControlled(_) => ATTR_ICE_CONTROLLED,
            Self::IceControlling(_) => ATTR_ICE_CONTROLLING,
            Self::Raw { attr_type, .. } => *attr_type,
        }
    }

    /// Encode this attribute's value payload (without the 4-byte TLV header).
    #[must_use]
    pub fn encode_value(&self, tx_id: &[u8; 12]) -> Vec<u8> {
        match self {
            Self::MappedAddress(addr) | Self::AlternateServer(addr) => {
                encode_plain_socket_addr(*addr)
            }
            Self::Username(s) | Self::Realm(s) | Self::Nonce(s) | Self::Software(s) => {
                s.as_bytes().to_vec()
            }
            Self::MessageIntegrity(mac) => mac.to_vec(),
            Self::ErrorCode(ec) => ec.encode(),
            Self::UnknownAttributes(attrs) => {
                let mut out = Vec::with_capacity(attrs.len() * 2);
                for &a in attrs {
                    out.extend_from_slice(&a.to_be_bytes());
                }
                out
            }
            Self::XorMappedAddress(xma) => xma.encode(tx_id),
            Self::Priority(p) => p.to_be_bytes().to_vec(),
            Self::UseCandidate => Vec::new(),
            Self::Fingerprint(fp) => fp.to_be_bytes().to_vec(),
            Self::IceControlled(tb) | Self::IceControlling(tb) => tb.to_be_bytes().to_vec(),
            Self::Raw { value, .. } => value.clone(),
        }
    }

    /// Decode a STUN attribute from its type code and raw value slice.
    pub fn decode(attr_type: u16, value: &[u8], tx_id: &[u8; 12]) -> Result<Self, WebRtcError> {
        match attr_type {
            ATTR_MAPPED_ADDRESS => Ok(Self::MappedAddress(decode_plain_socket_addr(value)?)),
            ATTR_ALTERNATE_SERVER => Ok(Self::AlternateServer(decode_plain_socket_addr(value)?)),
            ATTR_USERNAME => String::from_utf8(value.to_vec())
                .map(Self::Username)
                .map_err(|_| WebRtcError::StunInvalidAttribute("USERNAME invalid UTF-8".into())),
            ATTR_REALM => String::from_utf8(value.to_vec())
                .map(Self::Realm)
                .map_err(|_| WebRtcError::StunInvalidAttribute("REALM invalid UTF-8".into())),
            ATTR_NONCE => String::from_utf8(value.to_vec())
                .map(Self::Nonce)
                .map_err(|_| WebRtcError::StunInvalidAttribute("NONCE invalid UTF-8".into())),
            ATTR_SOFTWARE => String::from_utf8(value.to_vec())
                .map(Self::Software)
                .map_err(|_| WebRtcError::StunInvalidAttribute("SOFTWARE invalid UTF-8".into())),
            ATTR_MESSAGE_INTEGRITY => {
                if value.len() != 20 {
                    return Err(WebRtcError::StunInvalidAttribute(format!(
                        "MESSAGE-INTEGRITY must be 20 bytes, got {}",
                        value.len()
                    )));
                }
                let mut mac = [0u8; 20];
                mac.copy_from_slice(value);
                Ok(Self::MessageIntegrity(mac))
            }
            ATTR_ERROR_CODE => Ok(Self::ErrorCode(StunErrorCode::decode(value)?)),
            ATTR_UNKNOWN_ATTRIBUTES => {
                if !value.len().is_multiple_of(2) {
                    return Err(WebRtcError::StunInvalidAttribute(
                        "UNKNOWN-ATTRIBUTES length must be even".into(),
                    ));
                }
                let mut attrs = Vec::with_capacity(value.len() / 2);
                for chunk in value.as_chunks::<2>().0 {
                    attrs.push(u16::from_be_bytes([chunk[0], chunk[1]]));
                }
                Ok(Self::UnknownAttributes(attrs))
            }
            ATTR_XOR_MAPPED_ADDRESS => Ok(Self::XorMappedAddress(XorMappedAddress::decode(
                value, tx_id,
            )?)),
            ATTR_PRIORITY => {
                if value.len() != 4 {
                    return Err(WebRtcError::StunInvalidAttribute(
                        "PRIORITY must be 4 bytes".into(),
                    ));
                }
                Ok(Self::Priority(u32::from_be_bytes([
                    value[0], value[1], value[2], value[3],
                ])))
            }
            ATTR_USE_CANDIDATE => {
                if !value.is_empty() {
                    return Err(WebRtcError::StunInvalidAttribute(
                        "USE-CANDIDATE must be 0 bytes".into(),
                    ));
                }
                Ok(Self::UseCandidate)
            }
            ATTR_FINGERPRINT => {
                if value.len() != 4 {
                    return Err(WebRtcError::StunInvalidAttribute(
                        "FINGERPRINT must be 4 bytes".into(),
                    ));
                }
                Ok(Self::Fingerprint(u32::from_be_bytes([
                    value[0], value[1], value[2], value[3],
                ])))
            }
            ATTR_ICE_CONTROLLED => {
                if value.len() != 8 {
                    return Err(WebRtcError::StunInvalidAttribute(
                        "ICE-CONTROLLED must be 8 bytes".into(),
                    ));
                }
                Ok(Self::IceControlled(u64::from_be_bytes([
                    value[0], value[1], value[2], value[3], value[4], value[5], value[6], value[7],
                ])))
            }
            ATTR_ICE_CONTROLLING => {
                if value.len() != 8 {
                    return Err(WebRtcError::StunInvalidAttribute(
                        "ICE-CONTROLLING must be 8 bytes".into(),
                    ));
                }
                Ok(Self::IceControlling(u64::from_be_bytes([
                    value[0], value[1], value[2], value[3], value[4], value[5], value[6], value[7],
                ])))
            }
            _ => Ok(Self::Raw {
                attr_type,
                value: value.to_vec(),
            }),
        }
    }
}

/// Complete RFC 8489 STUN message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StunMessage {
    /// STUN message class.
    pub class: StunClass,
    /// STUN method.
    pub method: StunMethod,
    /// 96-bit transaction ID.
    pub transaction_id: [u8; 12],
    /// Ordered list of STUN attributes.
    pub attributes: Vec<StunAttribute>,
}

impl StunMessage {
    /// Create a new STUN message.
    #[must_use]
    pub fn new(class: StunClass, method: StunMethod, transaction_id: [u8; 12]) -> Self {
        Self {
            class,
            method,
            transaction_id,
            attributes: Vec::new(),
        }
    }

    /// Create a STUN Binding Request.
    #[must_use]
    pub fn binding_request(transaction_id: [u8; 12]) -> Self {
        Self::new(StunClass::Request, StunMethod::Binding, transaction_id)
    }

    /// Create a STUN Binding Success Response echoing `transaction_id` and
    /// setting `XOR-MAPPED-ADDRESS`.
    #[must_use]
    pub fn binding_success_response(transaction_id: [u8; 12], mapped: SocketAddr) -> Self {
        let mut msg = Self::new(
            StunClass::SuccessResponse,
            StunMethod::Binding,
            transaction_id,
        );
        msg.add_attribute(StunAttribute::XorMappedAddress(XorMappedAddress::new(
            mapped,
        )));
        msg
    }

    /// Create a STUN Binding Error Response.
    #[must_use]
    pub fn binding_error_response(transaction_id: [u8; 12], error: StunErrorCode) -> Self {
        let mut msg = Self::new(
            StunClass::ErrorResponse,
            StunMethod::Binding,
            transaction_id,
        );
        msg.add_attribute(StunAttribute::ErrorCode(error));
        msg
    }

    /// Create a STUN Binding Indication (e.g. ICE keepalive).
    #[must_use]
    pub fn binding_indication(transaction_id: [u8; 12]) -> Self {
        Self::new(StunClass::Indication, StunMethod::Binding, transaction_id)
    }

    /// Append an attribute to the message.
    pub fn add_attribute(&mut self, attr: StunAttribute) {
        self.attributes.push(attr);
    }

    /// Return the combined 16-bit STUN message type field.
    #[must_use]
    pub fn message_type(&self) -> u16 {
        self.class.to_type_bits() | self.method.to_type_bits()
    }

    /// Quick RFC 7983 check whether `buf` looks like a STUN packet.
    #[must_use]
    pub fn is_stun_packet(buf: &[u8]) -> bool {
        if buf.len() < STUN_HEADER_LEN {
            return false;
        }
        if (buf[0] & 0xC0) != 0 {
            return false;
        }
        let cookie = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
        if cookie != STUN_MAGIC_COOKIE {
            return false;
        }
        let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        msg_len.is_multiple_of(4) && STUN_HEADER_LEN + msg_len <= buf.len()
    }

    /// Encode the STUN message verbatim without automatically computing
    /// `MESSAGE-INTEGRITY` or `FINGERPRINT`.
    pub fn encode(&self) -> Result<Vec<u8>, WebRtcError> {
        let mut body = Vec::new();
        for attr in &self.attributes {
            Self::append_tlv(&mut body, attr.attr_type(), &attr.encode_value(&self.transaction_id))?;
        }
        Self::assemble_packet(self.message_type(), &self.transaction_id, &body)
    }

    /// Encode the STUN message and append RFC 8489 `MESSAGE-INTEGRITY`
    /// (HMAC-SHA1 using `integrity_key`) and optionally `FINGERPRINT`
    /// (CRC-32 XOR `0x5354554E`).
    ///
    /// Any existing `MessageIntegrity` or `Fingerprint` attributes on `self`
    /// are stripped before computing fresh values.
    pub fn encode_with_integrity(
        &self,
        integrity_key: Option<&[u8]>,
        add_fingerprint: bool,
    ) -> Result<Vec<u8>, WebRtcError> {
        let mut body = Vec::new();
        for attr in &self.attributes {
            if matches!(
                attr,
                StunAttribute::MessageIntegrity(_) | StunAttribute::Fingerprint(_)
            ) {
                continue;
            }
            Self::append_tlv(&mut body, attr.attr_type(), &attr.encode_value(&self.transaction_id))?;
        }

        let mut packet = Self::assemble_packet(self.message_type(), &self.transaction_id, &body)?;

        if let Some(key) = integrity_key {
            // RFC 8489 §14.4: length field includes MESSAGE-INTEGRITY (24 bytes),
            // excludes any attributes after it (such as FINGERPRINT).
            let len_with_mi = (body.len() + 24) as u16;
            packet[2..4].copy_from_slice(&len_with_mi.to_be_bytes());
            let mac = hmac_sha1(key, &packet);
            Self::append_tlv(&mut packet, ATTR_MESSAGE_INTEGRITY, &mac)?;
        }

        if add_fingerprint {
            // RFC 8489 §14.7: length field includes FINGERPRINT (8 bytes).
            let total_body_len = (packet.len() - STUN_HEADER_LEN + 8) as u16;
            packet[2..4].copy_from_slice(&total_body_len.to_be_bytes());
            let fp = crc32_ieee(&packet) ^ STUN_FINGERPRINT_XOR;
            Self::append_tlv(&mut packet, ATTR_FINGERPRINT, &fp.to_be_bytes())?;
        }

        Ok(packet)
    }

    /// Decode a STUN message without cryptographic verification.
    pub fn decode(buf: &[u8]) -> Result<Self, WebRtcError> {
        Self::decode_and_verify(buf, None, false)
    }

    /// Decode a STUN message and optionally verify `MESSAGE-INTEGRITY` and
    /// `FINGERPRINT` per RFC 8489 §14.4 and §14.7.
    pub fn decode_and_verify(
        buf: &[u8],
        integrity_key: Option<&[u8]>,
        require_fingerprint: bool,
    ) -> Result<Self, WebRtcError> {
        if buf.len() < STUN_HEADER_LEN {
            return Err(WebRtcError::BufferTooShort {
                expected: STUN_HEADER_LEN,
                actual: buf.len(),
            });
        }
        if (buf[0] & 0xC0) != 0 {
            return Err(WebRtcError::InvalidFraming(
                "STUN top 2 bits must be zero".into(),
            ));
        }
        let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
        let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        if !msg_len.is_multiple_of(4) {
            return Err(WebRtcError::InvalidFraming(format!(
                "STUN message length {msg_len} is not a multiple of 4"
            )));
        }
        let cookie = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
        if cookie != STUN_MAGIC_COOKIE {
            return Err(WebRtcError::InvalidFraming(format!(
                "STUN magic cookie mismatch: 0x{cookie:08x}"
            )));
        }
        let total_len = STUN_HEADER_LEN + msg_len;
        if buf.len() < total_len {
            return Err(WebRtcError::BufferTooShort {
                expected: total_len,
                actual: buf.len(),
            });
        }
        let packet = &buf[..total_len];

        let mut transaction_id = [0u8; 12];
        transaction_id.copy_from_slice(&packet[8..20]);

        let mut attributes = Vec::new();
        let mut offset = STUN_HEADER_LEN;
        let mut verified_integrity = false;
        let mut verified_fingerprint = false;

        while offset < total_len {
            if offset + 4 > total_len {
                return Err(WebRtcError::InvalidFraming(
                    "truncated STUN attribute header".into(),
                ));
            }
            let attr_type = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
            let attr_len = u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]) as usize;
            let val_start = offset + 4;
            let val_end = val_start + attr_len;
            if val_end > total_len {
                return Err(WebRtcError::InvalidFraming(format!(
                    "truncated STUN attribute 0x{attr_type:04x} value"
                )));
            }
            let padded_len = (attr_len + 3) & !3;
            let next_offset = val_start + padded_len;
            if next_offset > total_len {
                return Err(WebRtcError::InvalidFraming(
                    "truncated STUN attribute padding".into(),
                ));
            }

            let attr = StunAttribute::decode(attr_type, &packet[val_start..val_end], &transaction_id)?;

            if let StunAttribute::MessageIntegrity(expected_mac) = &attr
                && let Some(key) = integrity_key
            {
                // Reconstruct prefix up to MESSAGE-INTEGRITY with adjusted length.
                let mut prefix = packet[..offset].to_vec();
                let adjusted_len = (offset - STUN_HEADER_LEN + 24) as u16;
                prefix[2..4].copy_from_slice(&adjusted_len.to_be_bytes());
                let computed = hmac_sha1(key, &prefix);
                if !ct_eq(&computed, expected_mac) {
                    return Err(WebRtcError::StunIntegrityMismatch);
                }
                verified_integrity = true;
            }

            if let StunAttribute::Fingerprint(expected_fp) = &attr {
                // FINGERPRINT must be the last attribute.
                if next_offset != total_len {
                    return Err(WebRtcError::InvalidFraming(
                        "FINGERPRINT must be the final STUN attribute".into(),
                    ));
                }
                let computed = crc32_ieee(&packet[..offset]) ^ STUN_FINGERPRINT_XOR;
                if computed != *expected_fp {
                    return Err(WebRtcError::StunFingerprintMismatch);
                }
                verified_fingerprint = true;
            }

            attributes.push(attr);
            offset = next_offset;
        }

        if integrity_key.is_some() && !verified_integrity {
            return Err(WebRtcError::StunIntegrityMismatch);
        }
        if require_fingerprint && !verified_fingerprint {
            return Err(WebRtcError::StunFingerprintMismatch);
        }

        Ok(Self {
            class: StunClass::from_message_type(msg_type),
            method: StunMethod::from_message_type(msg_type),
            transaction_id,
            attributes,
        })
    }

    fn append_tlv(out: &mut Vec<u8>, attr_type: u16, value: &[u8]) -> Result<(), WebRtcError> {
        let len_u16 = u16::try_from(value.len()).map_err(|_| {
            WebRtcError::StunInvalidAttribute("attribute value exceeds 65535 bytes".into())
        })?;
        out.extend_from_slice(&attr_type.to_be_bytes());
        out.extend_from_slice(&len_u16.to_be_bytes());
        out.extend_from_slice(value);
        let pad = (4 - (value.len() % 4)) % 4;
        for _ in 0..pad {
            out.push(0x00);
        }
        Ok(())
    }

    fn assemble_packet(
        msg_type: u16,
        tx_id: &[u8; 12],
        body: &[u8],
    ) -> Result<Vec<u8>, WebRtcError> {
        let len_u16 = u16::try_from(body.len()).map_err(|_| {
            WebRtcError::InvalidFraming("STUN message body exceeds 65535 bytes".into())
        })?;
        let mut out = Vec::with_capacity(STUN_HEADER_LEN + body.len());
        out.extend_from_slice(&msg_type.to_be_bytes());
        out.extend_from_slice(&len_u16.to_be_bytes());
        out.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
        out.extend_from_slice(tx_id);
        out.extend_from_slice(body);
        Ok(out)
    }

    /// Get `USERNAME` attribute if present.
    #[must_use]
    pub fn username(&self) -> Option<&str> {
        self.attributes.iter().find_map(|a| match a {
            StunAttribute::Username(s) => Some(s.as_str()),
            _ => None,
        })
    }

    /// Get `XOR-MAPPED-ADDRESS` if present.
    #[must_use]
    pub fn xor_mapped_address(&self) -> Option<SocketAddr> {
        self.attributes.iter().find_map(|a| match a {
            StunAttribute::XorMappedAddress(x) => Some(x.addr),
            _ => None,
        })
    }

    /// Get `PRIORITY` if present.
    #[must_use]
    pub fn priority(&self) -> Option<u32> {
        self.attributes.iter().find_map(|a| match a {
            StunAttribute::Priority(p) => Some(*p),
            _ => None,
        })
    }

    /// Return `true` if `USE-CANDIDATE` is present.
    #[must_use]
    pub fn has_use_candidate(&self) -> bool {
        self.attributes
            .iter()
            .any(|a| matches!(a, StunAttribute::UseCandidate))
    }

    /// Get `ICE-CONTROLLING` tie-breaker if present.
    #[must_use]
    pub fn ice_controlling(&self) -> Option<u64> {
        self.attributes.iter().find_map(|a| match a {
            StunAttribute::IceControlling(tb) => Some(*tb),
            _ => None,
        })
    }

    /// Get `ICE-CONTROLLED` tie-breaker if present.
    #[must_use]
    pub fn ice_controlled(&self) -> Option<u64> {
        self.attributes.iter().find_map(|a| match a {
            StunAttribute::IceControlled(tb) => Some(*tb),
            _ => None,
        })
    }

    /// Get `ERROR-CODE` if present.
    #[must_use]
    pub fn error_code(&self) -> Option<&StunErrorCode> {
        self.attributes.iter().find_map(|a| match a {
            StunAttribute::ErrorCode(ec) => Some(ec),
            _ => None,
        })
    }

    /// Get `SOFTWARE` if present.
    #[must_use]
    pub fn software(&self) -> Option<&str> {
        self.attributes.iter().find_map(|a| match a {
            StunAttribute::Software(s) => Some(s.as_str()),
            _ => None,
        })
    }

    /// Get `FINGERPRINT` value if present.
    #[must_use]
    pub fn fingerprint(&self) -> Option<u32> {
        self.attributes.iter().find_map(|a| match a {
            StunAttribute::Fingerprint(fp) => Some(*fp),
            _ => None,
        })
    }
}

// ============================================================================
// Section 2: RFC 8445 ICE Agent
// ============================================================================

/// ICE controlling vs controlled agent role (RFC 8445 §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IceRole {
    /// Controlling agent (nominates candidate pairs).
    Controlling,
    /// Controlled agent (follows peer's `USE-CANDIDATE` nomination).
    Controlled,
}

impl IceRole {
    /// Return the opposite ICE role (used on 487 Role Conflict).
    #[must_use]
    pub fn flipped(self) -> Self {
        match self {
            Self::Controlling => Self::Controlled,
            Self::Controlled => Self::Controlling,
        }
    }
}

/// ICE candidate type (RFC 8445 §5.1.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CandidateType {
    /// Host candidate directly on a local interface.
    Host,
    /// Server-reflexive candidate learned from a STUN server.
    Srflx,
    /// Peer-reflexive candidate discovered during connectivity checks.
    Prflx,
    /// Relayed candidate allocated on a TURN server.
    Relay,
}

impl CandidateType {
    /// RFC 8445 §5.1.2.2 recommended type preference values (0..=126).
    #[must_use]
    pub fn default_type_preference(self) -> u32 {
        match self {
            Self::Host => 126,
            Self::Prflx => 110,
            Self::Srflx => 100,
            Self::Relay => 0,
        }
    }

    /// Canonical SDP `typ` token.
    #[must_use]
    pub fn as_sdp_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Srflx => "srflx",
            Self::Prflx => "prflx",
            Self::Relay => "relay",
        }
    }

    /// Parse from SDP `typ` token.
    pub fn from_sdp_str(s: &str) -> Result<Self, WebRtcError> {
        match s.to_ascii_lowercase().as_str() {
            "host" => Ok(Self::Host),
            "srflx" => Ok(Self::Srflx),
            "prflx" => Ok(Self::Prflx),
            "relay" => Ok(Self::Relay),
            other => Err(WebRtcError::IceError(format!(
                "unknown ICE candidate type '{other}'"
            ))),
        }
    }
}

/// ICE candidate transport protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CandidateTransport {
    /// UDP transport (RFC 8445).
    Udp,
    /// TCP transport (RFC 6544).
    Tcp,
}

impl CandidateTransport {
    /// Canonical SDP transport string.
    #[must_use]
    pub fn as_sdp_str(self) -> &'static str {
        match self {
            Self::Udp => "udp",
            Self::Tcp => "tcp",
        }
    }

    /// Parse transport string from SDP candidate line.
    pub fn from_sdp_str(s: &str) -> Result<Self, WebRtcError> {
        match s.to_ascii_lowercase().as_str() {
            "udp" => Ok(Self::Udp),
            "tcp" => Ok(Self::Tcp),
            other => Err(WebRtcError::IceError(format!(
                "unsupported ICE transport '{other}'"
            ))),
        }
    }
}

/// An RFC 8445 ICE candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceCandidate {
    /// Candidate foundation (1..32 alphanumeric chars).
    pub foundation: String,
    /// Component ID (1 = RTP/mux, 2 = RTCP).
    pub component: u16,
    /// Transport protocol.
    pub transport: CandidateTransport,
    /// RFC 8445 §5.1.2.1 32-bit candidate priority.
    pub priority: u32,
    /// Candidate IP address and port.
    pub address: SocketAddr,
    /// Candidate type (`host`, `srflx`, `prflx`, `relay`).
    pub candidate_type: CandidateType,
    /// Related address (`raddr`/`rport`) for non-host candidates.
    pub related_address: Option<SocketAddr>,
    /// Optional ICE ufrag extension attribute.
    pub ufrag: Option<String>,
    /// Optional ICE generation extension attribute.
    pub generation: Option<u32>,
}

impl IceCandidate {
    /// Compute RFC 8445 §5.1.2.1 candidate priority:
    /// `priority = (2^24)*(type_pref) + (2^8)*(local_pref) + (256 - component_id)`.
    #[must_use]
    pub fn compute_priority(type_pref: u32, local_pref: u32, component_id: u16) -> u32 {
        let tp = type_pref.min(126);
        let lp = local_pref.min(65535);
        let comp = u32::from(component_id.clamp(1, 256));
        (tp << 24) | (lp << 8) | (256 - comp)
    }

    /// Compute a deterministic foundation string from candidate type, base IP,
    /// STUN/TURN server IP, and transport (RFC 8445 §5.1.1.3).
    #[must_use]
    pub fn compute_foundation(
        candidate_type: CandidateType,
        base_ip: IpAddr,
        server_ip: Option<IpAddr>,
        transport: CandidateTransport,
    ) -> String {
        let mut h = Sha256::new();
        h.update(candidate_type.as_sdp_str().as_bytes());
        h.update(b"|");
        h.update(base_ip.to_string().as_bytes());
        h.update(b"|");
        if let Some(srv) = server_ip {
            h.update(srv.to_string().as_bytes());
        }
        h.update(b"|");
        h.update(transport.as_sdp_str().as_bytes());
        let digest = h.finalize();
        let val = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
        val.to_string()
    }

    /// Construct a host candidate with standard RFC 8445 priority and foundation.
    #[must_use]
    pub fn new_host(address: SocketAddr, component: u16, local_pref: u32) -> Self {
        let candidate_type = CandidateType::Host;
        let transport = CandidateTransport::Udp;
        let priority = Self::compute_priority(
            candidate_type.default_type_preference(),
            local_pref,
            component,
        );
        let foundation = Self::compute_foundation(candidate_type, address.ip(), None, transport);
        Self {
            foundation,
            component,
            transport,
            priority,
            address,
            candidate_type,
            related_address: None,
            ufrag: None,
            generation: Some(0),
        }
    }

    /// Construct a server-reflexive candidate.
    #[must_use]
    pub fn new_srflx(
        address: SocketAddr,
        related_address: SocketAddr,
        stun_server: IpAddr,
        component: u16,
        local_pref: u32,
    ) -> Self {
        let candidate_type = CandidateType::Srflx;
        let transport = CandidateTransport::Udp;
        let priority = Self::compute_priority(
            candidate_type.default_type_preference(),
            local_pref,
            component,
        );
        let foundation = Self::compute_foundation(
            candidate_type,
            related_address.ip(),
            Some(stun_server),
            transport,
        );
        Self {
            foundation,
            component,
            transport,
            priority,
            address,
            candidate_type,
            related_address: Some(related_address),
            ufrag: None,
            generation: Some(0),
        }
    }

    /// Construct a peer-reflexive candidate discovered during connectivity checks.
    #[must_use]
    pub fn new_prflx(
        address: SocketAddr,
        related_address: Option<SocketAddr>,
        component: u16,
        priority: u32,
    ) -> Self {
        let candidate_type = CandidateType::Prflx;
        let transport = CandidateTransport::Udp;
        let base_ip = related_address.map_or(address.ip(), |r| r.ip());
        let foundation = Self::compute_foundation(candidate_type, base_ip, None, transport);
        Self {
            foundation,
            component,
            transport,
            priority,
            address,
            candidate_type,
            related_address,
            ufrag: None,
            generation: Some(0),
        }
    }

    /// Construct a TURN relay candidate.
    #[must_use]
    pub fn new_relay(
        address: SocketAddr,
        related_address: SocketAddr,
        turn_server: IpAddr,
        component: u16,
        local_pref: u32,
    ) -> Self {
        let candidate_type = CandidateType::Relay;
        let transport = CandidateTransport::Udp;
        let priority = Self::compute_priority(
            candidate_type.default_type_preference(),
            local_pref,
            component,
        );
        let foundation = Self::compute_foundation(
            candidate_type,
            related_address.ip(),
            Some(turn_server),
            transport,
        );
        Self {
            foundation,
            component,
            transport,
            priority,
            address,
            candidate_type,
            related_address: Some(related_address),
            ufrag: None,
            generation: Some(0),
        }
    }

    /// Serialize to an SDP `a=candidate:...` attribute value (without the
    /// leading `candidate:` prefix).
    #[must_use]
    pub fn to_sdp_value(&self) -> String {
        let mut s = format!(
            "{} {} {} {} {} {} typ {}",
            self.foundation,
            self.component,
            self.transport.as_sdp_str(),
            self.priority,
            self.address.ip(),
            self.address.port(),
            self.candidate_type.as_sdp_str()
        );
        if let Some(rel) = self.related_address {
            s.push_str(&format!(" raddr {} rport {}", rel.ip(), rel.port()));
        }
        if let Some(generation) = self.generation {
            s.push_str(&format!(" generation {generation}"));
        }
        if let Some(ref ufrag) = self.ufrag {
            s.push_str(&format!(" ufrag {ufrag}"));
        }
        s
    }

    /// Parse an SDP `candidate:` attribute value (with or without leading
    /// `candidate:` or `a=candidate:`).
    pub fn from_sdp_value(raw: &str) -> Result<Self, WebRtcError> {
        let trimmed = raw
            .trim()
            .strip_prefix("a=")
            .unwrap_or(raw.trim());
        let body = trimmed
            .strip_prefix("candidate:")
            .unwrap_or(trimmed);
        let tokens: Vec<&str> = body.split_whitespace().collect();
        if tokens.len() < 8 || tokens[6] != "typ" {
            return Err(WebRtcError::SdpError(format!(
                "malformed ICE candidate line: '{raw}'"
            )));
        }
        let foundation = tokens[0].to_string();
        let component: u16 = tokens[1].parse().map_err(|_| {
            WebRtcError::SdpError(format!("invalid candidate component '{}'", tokens[1]))
        })?;
        let transport = CandidateTransport::from_sdp_str(tokens[2])?;
        let priority: u32 = tokens[3].parse().map_err(|_| {
            WebRtcError::SdpError(format!("invalid candidate priority '{}'", tokens[3]))
        })?;
        let ip: IpAddr = tokens[4].parse().map_err(|_| {
            WebRtcError::SdpError(format!("invalid candidate IP '{}'", tokens[4]))
        })?;
        let port: u16 = tokens[5].parse().map_err(|_| {
            WebRtcError::SdpError(format!("invalid candidate port '{}'", tokens[5]))
        })?;
        let candidate_type = CandidateType::from_sdp_str(tokens[7])?;

        let mut raddr: Option<IpAddr> = None;
        let mut rport: Option<u16> = None;
        let mut ufrag: Option<String> = None;
        let mut generation: Option<u32> = None;

        let mut i = 8;
        while i + 1 < tokens.len() {
            match tokens[i] {
                "raddr" => {
                    raddr = Some(tokens[i + 1].parse().map_err(|_| {
                        WebRtcError::SdpError(format!("invalid raddr '{}'", tokens[i + 1]))
                    })?);
                }
                "rport" => {
                    rport = Some(tokens[i + 1].parse().map_err(|_| {
                        WebRtcError::SdpError(format!("invalid rport '{}'", tokens[i + 1]))
                    })?);
                }
                "ufrag" => {
                    ufrag = Some(tokens[i + 1].to_string());
                }
                "generation" => {
                    generation = tokens[i + 1].parse().ok();
                }
                _ => {}
            }
            i += 2;
        }

        let related_address = match (raddr, rport) {
            (Some(rip), Some(rp)) => Some(SocketAddr::new(rip, rp)),
            _ => None,
        };

        Ok(Self {
            foundation,
            component,
            transport,
            priority,
            address: SocketAddr::new(ip, port),
            candidate_type,
            related_address,
            ufrag,
            generation,
        })
    }
}

/// Candidate pair state per RFC 8445 §6.1.2.6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CandidatePairState {
    /// Waiting for another pair with the same foundation to succeed.
    Frozen,
    /// Eligible to have a connectivity check sent.
    Waiting,
    /// Connectivity check transaction is currently in flight.
    InProgress,
    /// Connectivity check succeeded.
    Succeeded,
    /// Connectivity check timed out or returned a fatal error.
    Failed,
}

/// A local + remote ICE candidate pair in the checklist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidatePair {
    /// Unique pair identifier within the `IceAgent`.
    pub id: u64,
    /// Local candidate.
    pub local: IceCandidate,
    /// Remote candidate.
    pub remote: IceCandidate,
    /// RFC 8445 §6.1.2.3 64-bit pair priority.
    pub priority: u64,
    /// Current checklist state.
    pub state: CandidatePairState,
    /// Whether nomination (`USE-CANDIDATE`) has been requested or received.
    pub nominated: bool,
    /// Whether the nominated pair has been confirmed by a successful check.
    pub nominated_confirmed: bool,
    /// Number of connectivity check attempts made.
    pub check_attempts: u32,
    /// Timestamp (ms) of the last check sent.
    pub last_check_ms: Option<u64>,
    /// Timestamp (ms) of the last successful response.
    pub last_response_ms: Option<u64>,
    /// Most recent measured round-trip time in milliseconds.
    pub rtt_ms: Option<u64>,
}

impl CandidatePair {
    /// Compute RFC 8445 §6.1.2.3 candidate pair priority:
    /// `pair_priority = 2^32 * MIN(G, D) + 2 * MAX(G, D) + (G > D ? 1 : 0)`
    /// where `G` is the controlling agent's candidate priority and `D` is the
    /// controlled agent's candidate priority.
    #[must_use]
    pub fn compute_pair_priority(controlling_prio: u32, controlled_prio: u32) -> u64 {
        let g = u64::from(controlling_prio);
        let d = u64::from(controlled_prio);
        let min_gd = g.min(d);
        let max_gd = g.max(d);
        let tie = u64::from(g > d);
        (min_gd << 32) + 2 * max_gd + tie
    }

    /// Combined pair foundation key `(local_foundation, remote_foundation)`.
    #[must_use]
    pub fn pair_foundation(&self) -> (String, String) {
        (self.local.foundation.clone(), self.remote.foundation.clone())
    }
}

/// Overall ICE connection state (W3C WebRTC `RTCIceConnectionState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IceConnectionState {
    /// Initial state before candidates are paired.
    New,
    /// Connectivity checks are in progress.
    Checking,
    /// At least one valid pair succeeded; nomination may still be settling.
    Connected,
    /// A nominated pair is confirmed and active.
    Completed,
    /// All candidate pairs failed or consent expired irrecoverably.
    Failed,
    /// Consent freshness timed out transiently.
    Disconnected,
    /// Agent closed.
    Closed,
}

/// ICE nomination strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NominationMode {
    /// Regular nomination (RFC 8445 §8.1.1): send initial check without
    /// `USE-CANDIDATE`, then send a second check with `USE-CANDIDATE`.
    Regular,
    /// Aggressive nomination: include `USE-CANDIDATE` on every connectivity
    /// check sent by the controlling agent.
    Aggressive,
}

/// Configuration for `IceAgent`.
#[derive(Debug, Clone)]
pub struct IceConfig {
    /// Initial ICE role (`Controlling` or `Controlled`).
    pub role: IceRole,
    /// Nomination mode (`Regular` or `Aggressive`).
    pub nomination_mode: NominationMode,
    /// Local ICE username fragment (`ice-ufrag`).
    pub local_ufrag: String,
    /// Local ICE password (`ice-pwd`).
    pub local_pwd: String,
    /// 64-bit tie-breaker for role conflict resolution (RFC 8445 §7.3.1.1).
    pub tie_breaker: u64,
    /// Transaction pacing interval Ta in milliseconds (default 50ms).
    pub ta_pacing_ms: u64,
    /// Initial STUN RTO in milliseconds (default 500ms).
    pub rto_ms: u64,
    /// Maximum STUN retransmissions per transaction (default 7).
    pub max_retransmits: u32,
    /// RFC 7675 consent freshness check interval in milliseconds (default 5000ms).
    pub consent_interval_ms: u64,
    /// RFC 7675 consent freshness timeout in milliseconds (default 30000ms).
    pub consent_timeout_ms: u64,
    /// PRNG seed for transaction IDs.
    pub rng_seed: u64,
}

impl IceConfig {
    /// Create a sensible default `IceConfig` for the given role and credentials.
    #[must_use]
    pub fn new(
        role: IceRole,
        local_ufrag: impl Into<String>,
        local_pwd: impl Into<String>,
        tie_breaker: u64,
    ) -> Self {
        Self {
            role,
            nomination_mode: NominationMode::Regular,
            local_ufrag: local_ufrag.into(),
            local_pwd: local_pwd.into(),
            tie_breaker,
            ta_pacing_ms: 50,
            rto_ms: 500,
            max_retransmits: 7,
            consent_interval_ms: 5_000,
            consent_timeout_ms: 30_000,
            rng_seed: tie_breaker ^ 0xA5A5_5A5A_1234_5678,
        }
    }
}

/// Outbound STUN packet emitted by `IceAgent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceOutboundPacket {
    /// Local source address to send from.
    pub from: SocketAddr,
    /// Remote destination address to send to.
    pub to: SocketAddr,
    /// Wire-encoded STUN bytes.
    pub data: Vec<u8>,
    /// Associated candidate pair ID, if any.
    pub pair_id: Option<u64>,
    /// True if this packet is an RFC 7675 consent freshness request.
    pub is_consent: bool,
}

#[derive(Debug, Clone)]
struct IceTransaction {
    pair_id: u64,
    from: SocketAddr,
    to: SocketAddr,
    sent_at_ms: u64,
    next_retransmit_ms: u64,
    retransmits: u32,
    use_candidate: bool,
    is_consent: bool,
    wire_bytes: Vec<u8>,
}

/// Telemetry counters for an `IceAgent`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IceStats {
    pub checks_sent: u64,
    pub checks_received: u64,
    pub responses_sent: u64,
    pub responses_received: u64,
    pub role_conflicts: u64,
    pub consent_checks_sent: u64,
    pub consent_responses_received: u64,
    pub prflx_discovered: u64,
}

/// RFC 8445 Full ICE Agent.
#[derive(Debug, Clone)]
pub struct IceAgent {
    config: IceConfig,
    role: IceRole,
    remote_ufrag: Option<String>,
    remote_pwd: Option<String>,
    local_candidates: Vec<IceCandidate>,
    remote_candidates: Vec<IceCandidate>,
    pairs: Vec<CandidatePair>,
    triggered_queue: VecDeque<u64>,
    transactions: HashMap<[u8; 12], IceTransaction>,
    state: IceConnectionState,
    selected_pair_id: Option<u64>,
    next_pair_id: u64,
    last_pace_ms: Option<u64>,
    last_consent_sent_ms: Option<u64>,
    last_consent_ok_ms: Option<u64>,
    rng: DeterministicRng,
    stats: IceStats,
}

impl IceAgent {
    /// Create a new `IceAgent`.
    #[must_use]
    pub fn new(config: IceConfig) -> Self {
        let role = config.role;
        let rng = DeterministicRng::new(config.rng_seed);
        Self {
            config,
            role,
            remote_ufrag: None,
            remote_pwd: None,
            local_candidates: Vec::new(),
            remote_candidates: Vec::new(),
            pairs: Vec::new(),
            triggered_queue: VecDeque::new(),
            transactions: HashMap::new(),
            state: IceConnectionState::New,
            selected_pair_id: None,
            next_pair_id: 1,
            last_pace_ms: None,
            last_consent_sent_ms: None,
            last_consent_ok_ms: None,
            rng,
            stats: IceStats::default(),
        }
    }

    /// Current ICE role (may change if a 487 Role Conflict was resolved).
    #[must_use]
    pub fn role(&self) -> IceRole {
        self.role
    }

    /// Current ICE connection state.
    #[must_use]
    pub fn state(&self) -> IceConnectionState {
        self.state
    }

    /// Local ICE ufrag.
    #[must_use]
    pub fn local_ufrag(&self) -> &str {
        &self.config.local_ufrag
    }

    /// Local ICE pwd.
    #[must_use]
    pub fn local_pwd(&self) -> &str {
        &self.config.local_pwd
    }

    /// Set remote ICE credentials learned from SDP.
    pub fn set_remote_credentials(
        &mut self,
        ufrag: impl Into<String>,
        pwd: impl Into<String>,
    ) {
        self.remote_ufrag = Some(ufrag.into());
        self.remote_pwd = Some(pwd.into());
    }

    /// Add a local candidate and form pairs with all compatible remote candidates.
    pub fn add_local_candidate(&mut self, candidate: IceCandidate) {
        if self.local_candidates.iter().any(|c| {
            c.address == candidate.address
                && c.component == candidate.component
                && c.transport == candidate.transport
        }) {
            return;
        }
        let remote_snapshot = self.remote_candidates.clone();
        self.local_candidates.push(candidate.clone());
        for remote in &remote_snapshot {
            self.try_form_pair(&candidate, remote);
        }
        self.sort_and_unfreeze_pairs();
    }

    /// Add a remote candidate and form pairs with all compatible local candidates.
    pub fn add_remote_candidate(&mut self, candidate: IceCandidate) {
        if self.remote_candidates.iter().any(|c| {
            c.address == candidate.address
                && c.component == candidate.component
                && c.transport == candidate.transport
        }) {
            return;
        }
        let local_snapshot = self.local_candidates.clone();
        self.remote_candidates.push(candidate.clone());
        for local in &local_snapshot {
            self.try_form_pair(local, &candidate);
        }
        self.sort_and_unfreeze_pairs();
    }

    /// Read-only view of local candidates.
    #[must_use]
    pub fn local_candidates(&self) -> &[IceCandidate] {
        &self.local_candidates
    }

    /// Read-only view of remote candidates.
    #[must_use]
    pub fn remote_candidates(&self) -> &[IceCandidate] {
        &self.remote_candidates
    }

    /// Read-only view of all candidate pairs sorted by descending priority.
    #[must_use]
    pub fn pairs(&self) -> &[CandidatePair] {
        &self.pairs
    }

    /// Return the currently selected/nominated pair, if any.
    #[must_use]
    pub fn selected_pair(&self) -> Option<&CandidatePair> {
        let id = self.selected_pair_id?;
        self.pairs.iter().find(|p| p.id == id)
    }

    /// Return ICE statistics snapshot.
    #[must_use]
    pub fn stats(&self) -> &IceStats {
        &self.stats
    }

    /// Perform an ICE restart with fresh local credentials (RFC 8445 §9).
    pub fn restart(&mut self, new_ufrag: impl Into<String>, new_pwd: impl Into<String>) {
        self.config.local_ufrag = new_ufrag.into();
        self.config.local_pwd = new_pwd.into();
        self.pairs.clear();
        self.triggered_queue.clear();
        self.transactions.clear();
        self.selected_pair_id = None;
        self.last_consent_sent_ms = None;
        self.last_consent_ok_ms = None;
        self.state = IceConnectionState::New;
        let locals = self.local_candidates.clone();
        let remotes = self.remote_candidates.clone();
        for l in &locals {
            for r in &remotes {
                self.try_form_pair(l, r);
            }
        }
        self.sort_and_unfreeze_pairs();
    }

    /// Close the ICE agent.
    pub fn close(&mut self) {
        self.state = IceConnectionState::Closed;
        self.transactions.clear();
        self.triggered_queue.clear();
    }

    fn pair_priority_for(&self, local_prio: u32, remote_prio: u32) -> u64 {
        match self.role {
            IceRole::Controlling => CandidatePair::compute_pair_priority(local_prio, remote_prio),
            IceRole::Controlled => CandidatePair::compute_pair_priority(remote_prio, local_prio),
        }
    }

    fn try_form_pair(&mut self, local: &IceCandidate, remote: &IceCandidate) {
        if local.transport != remote.transport || local.component != remote.component {
            return;
        }
        if local.address.is_ipv4() != remote.address.is_ipv4() {
            return;
        }
        if self
            .pairs
            .iter()
            .any(|p| p.local.address == local.address && p.remote.address == remote.address)
        {
            return;
        }
        let priority = self.pair_priority_for(local.priority, remote.priority);
        let id = self.next_pair_id;
        self.next_pair_id += 1;
        self.pairs.push(CandidatePair {
            id,
            local: local.clone(),
            remote: remote.clone(),
            priority,
            state: CandidatePairState::Frozen,
            nominated: false,
            nominated_confirmed: false,
            check_attempts: 0,
            last_check_ms: None,
            last_response_ms: None,
            rtt_ms: None,
        });
    }

    fn sort_and_unfreeze_pairs(&mut self) {
        self.pairs.sort_by_key(|p| std::cmp::Reverse(p.priority));
        // RFC 8445 §6.1.2.6: For each distinct foundation, unfreeze the
        // highest-priority pair (with lowest component ID) if none in that
        // foundation are already unfrozen.
        let mut active_foundations: BTreeSet<(String, String)> = BTreeSet::new();
        for p in &self.pairs {
            if p.state != CandidatePairState::Frozen {
                active_foundations.insert(p.pair_foundation());
            }
        }
        for p in &mut self.pairs {
            let f = p.pair_foundation();
            if p.state == CandidatePairState::Frozen && !active_foundations.contains(&f) {
                p.state = CandidatePairState::Waiting;
                active_foundations.insert(f);
            }
        }
        if !self.pairs.is_empty() && self.state == IceConnectionState::New {
            self.state = IceConnectionState::Checking;
        }
    }

    fn recompute_all_pair_priorities(&mut self) {
        for p in &mut self.pairs {
            p.priority = match self.role {
                IceRole::Controlling => {
                    CandidatePair::compute_pair_priority(p.local.priority, p.remote.priority)
                }
                IceRole::Controlled => {
                    CandidatePair::compute_pair_priority(p.remote.priority, p.local.priority)
                }
            };
        }
        self.pairs.sort_by_key(|p| std::cmp::Reverse(p.priority));
    }

    /// Advance timers, emit paced connectivity checks, retransmissions,
    /// nomination checks, and RFC 7675 consent freshness probes.
    pub fn poll_outbound(&mut self, now_ms: u64) -> Vec<IceOutboundPacket> {
        if self.state == IceConnectionState::Closed || self.state == IceConnectionState::Failed {
            return Vec::new();
        }
        let mut outbound = Vec::new();

        // 1. Retransmit expired in-flight transactions or mark them failed.
        let mut timed_out_txs = Vec::new();
        for (tx_id, tx) in &mut self.transactions {
            if now_ms >= tx.next_retransmit_ms {
                if tx.retransmits >= self.config.max_retransmits {
                    timed_out_txs.push((*tx_id, tx.pair_id, tx.is_consent));
                } else {
                    tx.retransmits += 1;
                    let backoff = self.config.rto_ms.saturating_mul(1u64 << tx.retransmits.min(4));
                    tx.next_retransmit_ms = now_ms.saturating_add(backoff);
                    outbound.push(IceOutboundPacket {
                        from: tx.from,
                        to: tx.to,
                        data: tx.wire_bytes.clone(),
                        pair_id: Some(tx.pair_id),
                        is_consent: tx.is_consent,
                    });
                }
            }
        }
        for (tx_id, pair_id, is_consent) in timed_out_txs {
            self.transactions.remove(&tx_id);
            if !is_consent
                && let Some(pair) = self.pairs.iter_mut().find(|p| p.id == pair_id)
                && pair.state == CandidatePairState::InProgress
            {
                pair.state = CandidatePairState::Failed;
            }
        }

        // 2. Check RFC 7675 consent freshness timeout if connected/completed.
        if matches!(
            self.state,
            IceConnectionState::Connected | IceConnectionState::Completed
        ) {
            if let Some(last_ok) = self.last_consent_ok_ms
                && now_ms.saturating_sub(last_ok) >= self.config.consent_timeout_ms
            {
                self.state = IceConnectionState::Disconnected;
            }
            if let Some(sel_id) = self.selected_pair_id {
                let due = match self.last_consent_sent_ms {
                    None => true,
                    Some(prev) => now_ms.saturating_sub(prev) >= self.config.consent_interval_ms,
                };
                if due
                    && let Some(pkt) = self.build_check_for_pair(sel_id, false, true, now_ms)
                {
                    self.last_consent_sent_ms = Some(now_ms);
                    self.stats.consent_checks_sent += 1;
                    outbound.push(pkt);
                }
            }
        }

        // 3. Respect Ta pacing before starting a new connectivity check.
        let pace_ok = match self.last_pace_ms {
            None => true,
            Some(prev) => now_ms.saturating_sub(prev) >= self.config.ta_pacing_ms,
        };
        if pace_ok && self.remote_ufrag.is_some() && self.remote_pwd.is_some() {
            // 3a. Triggered check queue has highest priority (RFC 8445 §7.3.1.4).
            let mut dispatched = false;
            while let Some(pair_id) = self.triggered_queue.pop_front() {
                let use_cand = self.role == IceRole::Controlling
                    && self.config.nomination_mode == NominationMode::Aggressive;
                if let Some(pkt) = self.build_check_for_pair(pair_id, use_cand, false, now_ms) {
                    self.last_pace_ms = Some(now_ms);
                    outbound.push(pkt);
                    dispatched = true;
                    break;
                }
            }

            // 3b. Regular nomination check: if Controlling and a pair succeeded
            //     but is not yet nominated, send a nominating check.
            if !dispatched && self.role == IceRole::Controlling {
                let nom_candidate = self
                    .pairs
                    .iter()
                    .find(|p| p.state == CandidatePairState::Succeeded && !p.nominated)
                    .map(|p| p.id);
                if let Some(pair_id) = nom_candidate {
                    if let Some(pair) = self.pairs.iter_mut().find(|p| p.id == pair_id) {
                        pair.nominated = true;
                    }
                    if let Some(pkt) = self.build_check_for_pair(pair_id, true, false, now_ms) {
                        self.last_pace_ms = Some(now_ms);
                        outbound.push(pkt);
                        dispatched = true;
                    }
                }
            }

            // 3c. Ordinary Waiting pair (or Frozen pair if no Waiting pairs remain).
            if !dispatched {
                let next_pair_id = self
                    .pairs
                    .iter()
                    .find(|p| p.state == CandidatePairState::Waiting)
                    .or_else(|| {
                        self.pairs
                            .iter()
                            .find(|p| p.state == CandidatePairState::Frozen)
                    })
                    .map(|p| p.id);
                if let Some(pair_id) = next_pair_id {
                    let use_cand = self.role == IceRole::Controlling
                        && self.config.nomination_mode == NominationMode::Aggressive;
                    if use_cand
                        && let Some(pair) = self.pairs.iter_mut().find(|p| p.id == pair_id)
                    {
                        pair.nominated = true;
                    }
                    if let Some(pkt) = self.build_check_for_pair(pair_id, use_cand, false, now_ms) {
                        self.last_pace_ms = Some(now_ms);
                        outbound.push(pkt);
                    }
                }
            }
        }

        self.refresh_connection_state();
        outbound
    }

    fn build_check_for_pair(
        &mut self,
        pair_id: u64,
        use_candidate: bool,
        is_consent: bool,
        now_ms: u64,
    ) -> Option<IceOutboundPacket> {
        let remote_ufrag = self.remote_ufrag.clone()?;
        let remote_pwd = self.remote_pwd.clone()?;
        let pair = self.pairs.iter_mut().find(|p| p.id == pair_id)?;

        let tx_id = self.rng.next_transaction_id();
        let mut msg = StunMessage::binding_request(tx_id);
        let username = format!("{remote_ufrag}:{}", self.config.local_ufrag);
        msg.add_attribute(StunAttribute::Username(username));
        let prflx_priority = IceCandidate::compute_priority(
            CandidateType::Prflx.default_type_preference(),
            65535,
            pair.local.component,
        );
        msg.add_attribute(StunAttribute::Priority(prflx_priority));
        match self.role {
            IceRole::Controlling => {
                msg.add_attribute(StunAttribute::IceControlling(self.config.tie_breaker));
            }
            IceRole::Controlled => {
                msg.add_attribute(StunAttribute::IceControlled(self.config.tie_breaker));
            }
        }
        if use_candidate && self.role == IceRole::Controlling {
            msg.add_attribute(StunAttribute::UseCandidate);
        }

        let wire_bytes = msg
            .encode_with_integrity(Some(remote_pwd.as_bytes()), true)
            .ok()?;

        if !is_consent {
            pair.state = CandidatePairState::InProgress;
            pair.check_attempts += 1;
            pair.last_check_ms = Some(now_ms);
        }

        let from = pair.local.address;
        let to = pair.remote.address;
        self.transactions.insert(
            tx_id,
            IceTransaction {
                pair_id,
                from,
                to,
                sent_at_ms: now_ms,
                next_retransmit_ms: now_ms.saturating_add(self.config.rto_ms),
                retransmits: 0,
                use_candidate,
                is_consent,
                wire_bytes: wire_bytes.clone(),
            },
        );
        self.stats.checks_sent += 1;

        Some(IceOutboundPacket {
            from,
            to,
            data: wire_bytes,
            pair_id: Some(pair_id),
            is_consent,
        })
    }

    /// Process an incoming STUN packet on the ICE transport socket.
    pub fn handle_incoming_stun(
        &mut self,
        from: SocketAddr,
        to: SocketAddr,
        data: &[u8],
        now_ms: u64,
    ) -> Result<Vec<IceOutboundPacket>, WebRtcError> {
        if self.state == IceConnectionState::Closed {
            return Err(WebRtcError::IceError("ICE agent is closed".into()));
        }

        // First peek header to determine class so we know which key verifies MESSAGE-INTEGRITY.
        let raw_msg = StunMessage::decode(data)?;
        match raw_msg.class {
            StunClass::Request => {
                let verified = StunMessage::decode_and_verify(
                    data,
                    Some(self.config.local_pwd.as_bytes()),
                    true,
                )?;
                self.handle_binding_request(from, to, &verified, now_ms)
            }
            StunClass::SuccessResponse => {
                let key = self.remote_pwd.as_deref().map(str::as_bytes);
                let verified = StunMessage::decode_and_verify(data, key, true)?;
                self.handle_binding_success_response(&verified, now_ms)?;
                Ok(Vec::new())
            }
            StunClass::ErrorResponse => {
                let key = self.remote_pwd.as_deref().map(str::as_bytes);
                let verified = StunMessage::decode_and_verify(data, key, true)?;
                self.handle_binding_error_response(&verified, now_ms)?;
                Ok(Vec::new())
            }
            StunClass::Indication => {
                // Binding indication acts as keepalive; refresh consent timestamp.
                self.last_consent_ok_ms = Some(now_ms);
                Ok(Vec::new())
            }
        }
    }

    fn handle_binding_request(
        &mut self,
        from: SocketAddr,
        to: SocketAddr,
        req: &StunMessage,
        now_ms: u64,
    ) -> Result<Vec<IceOutboundPacket>, WebRtcError> {
        self.stats.checks_received += 1;
        let expected_prefix = format!("{}:", self.config.local_ufrag);
        let username = req.username().ok_or_else(|| {
            WebRtcError::IceError("incoming STUN request missing USERNAME".into())
        })?;
        if !username.starts_with(&expected_prefix) {
            let err_msg = StunMessage::binding_error_response(
                req.transaction_id,
                StunErrorCode::unauthorized(),
            );
            let wire = err_msg.encode_with_integrity(None, true)?;
            return Ok(vec![IceOutboundPacket {
                from: to,
                to: from,
                data: wire,
                pair_id: None,
                is_consent: false,
            }]);
        }

        // RFC 8445 §7.3.1.1 Role conflict detection & tie-breaking.
        let peer_is_controlling = req.ice_controlling();
        let peer_is_controlled = req.ice_controlled();

        if let (IceRole::Controlling, Some(peer_tb)) = (self.role, peer_is_controlling) {
            self.stats.role_conflicts += 1;
            if self.config.tie_breaker >= peer_tb {
                // We win: reply 487 Role Conflict.
                let err_msg = StunMessage::binding_error_response(
                    req.transaction_id,
                    StunErrorCode::role_conflict(),
                );
                let wire = err_msg
                    .encode_with_integrity(Some(self.config.local_pwd.as_bytes()), true)?;
                self.stats.responses_sent += 1;
                return Ok(vec![IceOutboundPacket {
                    from: to,
                    to: from,
                    data: wire,
                    pair_id: None,
                    is_consent: false,
                }]);
            }
            // Peer wins: we switch to Controlled and recompute pair priorities.
            self.role = IceRole::Controlled;
            self.recompute_all_pair_priorities();
        } else if let (IceRole::Controlled, Some(peer_tb)) = (self.role, peer_is_controlled) {
            self.stats.role_conflicts += 1;
            if self.config.tie_breaker < peer_tb {
                // Peer has larger tie-breaker while both Controlled -> reply 487.
                let err_msg = StunMessage::binding_error_response(
                    req.transaction_id,
                    StunErrorCode::role_conflict(),
                );
                let wire = err_msg
                    .encode_with_integrity(Some(self.config.local_pwd.as_bytes()), true)?;
                self.stats.responses_sent += 1;
                return Ok(vec![IceOutboundPacket {
                    from: to,
                    to: from,
                    data: wire,
                    pair_id: None,
                    is_consent: false,
                }]);
            }
            // We have larger or equal tie-breaker -> switch to Controlling.
            self.role = IceRole::Controlling;
            self.recompute_all_pair_priorities();
        }

        // Discover peer-reflexive remote candidate if `from` is unknown.
        if !self.remote_candidates.iter().any(|c| c.address == from) {
            let prio = req.priority().unwrap_or_else(|| {
                IceCandidate::compute_priority(
                    CandidateType::Prflx.default_type_preference(),
                    65535,
                    1,
                )
            });
            let prflx = IceCandidate::new_prflx(from, None, 1, prio);
            self.stats.prflx_discovered += 1;
            self.add_remote_candidate(prflx);
        }

        // Find or match the candidate pair and enqueue triggered check.
        if let Some(pair) = self
            .pairs
            .iter_mut()
            .find(|p| p.local.address == to && p.remote.address == from)
        {
            let pair_id = pair.id;
            if req.has_use_candidate() && self.role == IceRole::Controlled {
                pair.nominated = true;
                if pair.state == CandidatePairState::Succeeded {
                    pair.nominated_confirmed = true;
                    self.selected_pair_id = Some(pair_id);
                    self.state = IceConnectionState::Completed;
                }
            }
            if matches!(
                pair.state,
                CandidatePairState::Frozen
                    | CandidatePairState::Waiting
                    | CandidatePairState::Failed
            ) {
                pair.state = CandidatePairState::Waiting;
                if !self.triggered_queue.contains(&pair_id) {
                    self.triggered_queue.push_back(pair_id);
                }
            }
        }

        self.last_consent_ok_ms = Some(now_ms);
        let resp = StunMessage::binding_success_response(req.transaction_id, from);
        let wire = resp.encode_with_integrity(Some(self.config.local_pwd.as_bytes()), true)?;
        self.stats.responses_sent += 1;

        Ok(vec![IceOutboundPacket {
            from: to,
            to: from,
            data: wire,
            pair_id: None,
            is_consent: false,
        }])
    }

    fn handle_binding_success_response(
        &mut self,
        resp: &StunMessage,
        now_ms: u64,
    ) -> Result<(), WebRtcError> {
        let Some(tx) = self.transactions.remove(&resp.transaction_id) else {
            return Ok(());
        };
        self.stats.responses_received += 1;
        self.last_consent_ok_ms = Some(now_ms);

        if tx.is_consent {
            self.stats.consent_responses_received += 1;
            if self.state == IceConnectionState::Disconnected {
                self.state = IceConnectionState::Completed;
            }
            return Ok(());
        }

        let rtt = now_ms.saturating_sub(tx.sent_at_ms);
        let mut succeeded_foundation: Option<(String, String)> = None;

        if let Some(pair) = self.pairs.iter_mut().find(|p| p.id == tx.pair_id) {
            pair.state = CandidatePairState::Succeeded;
            pair.last_response_ms = Some(now_ms);
            pair.rtt_ms = Some(rtt);
            succeeded_foundation = Some(pair.pair_foundation());

            if tx.use_candidate || (self.role == IceRole::Controlled && pair.nominated) {
                pair.nominated = true;
                pair.nominated_confirmed = true;
                self.selected_pair_id = Some(pair.id);
            } else if self.selected_pair_id.is_none() {
                self.selected_pair_id = Some(pair.id);
            }
        }

        // Unfreeze remaining pairs with the same foundation (RFC 8445 §7.2.5.3.3).
        if let Some(found) = succeeded_foundation {
            for p in &mut self.pairs {
                if p.state == CandidatePairState::Frozen && p.pair_foundation() == found {
                    p.state = CandidatePairState::Waiting;
                }
            }
        }

        self.refresh_connection_state();
        Ok(())
    }

    fn handle_binding_error_response(
        &mut self,
        resp: &StunMessage,
        _now_ms: u64,
    ) -> Result<(), WebRtcError> {
        let Some(tx) = self.transactions.remove(&resp.transaction_id) else {
            return Ok(());
        };
        self.stats.responses_received += 1;
        let code = resp.error_code().map_or(500, |e| e.code);
        if code == 487 {
            // RFC 8445 §7.2.5.1: Switch role, recompute pair priorities, retry.
            self.stats.role_conflicts += 1;
            self.role = self.role.flipped();
            self.recompute_all_pair_priorities();
            if let Some(pair) = self.pairs.iter_mut().find(|p| p.id == tx.pair_id) {
                pair.state = CandidatePairState::Waiting;
                if !self.triggered_queue.contains(&pair.id) {
                    self.triggered_queue.push_back(pair.id);
                }
            }
            return Ok(());
        }

        if let Some(pair) = self.pairs.iter_mut().find(|p| p.id == tx.pair_id) {
            pair.state = CandidatePairState::Failed;
        }
        self.refresh_connection_state();
        Ok(())
    }

    fn refresh_connection_state(&mut self) {
        if matches!(
            self.state,
            IceConnectionState::Closed | IceConnectionState::Disconnected
        ) {
            return;
        }
        if self.pairs.iter().any(|p| p.nominated_confirmed) {
            self.state = IceConnectionState::Completed;
            return;
        }
        if self
            .pairs
            .iter()
            .any(|p| p.state == CandidatePairState::Succeeded)
        {
            self.state = IceConnectionState::Connected;
            return;
        }
        if !self.pairs.is_empty()
            && self
                .pairs
                .iter()
                .all(|p| p.state == CandidatePairState::Failed)
            && self.transactions.is_empty()
        {
            self.state = IceConnectionState::Failed;
        }
    }
}

// ============================================================================
// Section 3: RFC 8866 / RFC 3264 SDP Offer/Answer Engine
// ============================================================================

/// SDP media stream direction (RFC 8866 §6.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SdpDirection {
    /// Bidirectional media (`a=sendrecv`).
    SendRecv,
    /// Outbound only (`a=sendonly`).
    SendOnly,
    /// Inbound only (`a=recvonly`).
    RecvOnly,
    /// Paused / inactive (`a=inactive`).
    Inactive,
}

impl SdpDirection {
    /// Canonical SDP attribute token.
    #[must_use]
    pub fn as_sdp_str(self) -> &'static str {
        match self {
            Self::SendRecv => "sendrecv",
            Self::SendOnly => "sendonly",
            Self::RecvOnly => "recvonly",
            Self::Inactive => "inactive",
        }
    }

    /// Parse direction token.
    #[must_use]
    pub fn from_sdp_str(s: &str) -> Option<Self> {
        match s.trim() {
            "sendrecv" => Some(Self::SendRecv),
            "sendonly" => Some(Self::SendOnly),
            "recvonly" => Some(Self::RecvOnly),
            "inactive" => Some(Self::Inactive),
            _ => None,
        }
    }

    /// RFC 3264 §6.1 offer/answer direction negotiation.
    /// Given the remote `offer` direction and our `local_cap` capability,
    /// returns the negotiated answer direction.
    #[must_use]
    pub fn negotiate(offer: Self, local_cap: Self) -> Self {
        let local_can_send = matches!(local_cap, Self::SendRecv | Self::SendOnly);
        let local_can_recv = matches!(local_cap, Self::SendRecv | Self::RecvOnly);

        match offer {
            Self::SendRecv => match (local_can_send, local_can_recv) {
                (true, true) => Self::SendRecv,
                (true, false) => Self::SendOnly,
                (false, true) => Self::RecvOnly,
                (false, false) => Self::Inactive,
            },
            Self::SendOnly => {
                if local_can_recv {
                    Self::RecvOnly
                } else {
                    Self::Inactive
                }
            }
            Self::RecvOnly => {
                if local_can_send {
                    Self::SendOnly
                } else {
                    Self::Inactive
                }
            }
            Self::Inactive => Self::Inactive,
        }
    }
}

/// DTLS setup role attribute (RFC 4145 / RFC 5763).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DtlsSetup {
    /// Offerer allows either active or passive (`a=setup:actpass`).
    Actpass,
    /// Initiates the DTLS handshake as client (`a=setup:active`).
    Active,
    /// Waits for incoming DTLS ClientHello as server (`a=setup:passive`).
    Passive,
}

impl DtlsSetup {
    /// Canonical SDP token.
    #[must_use]
    pub fn as_sdp_str(self) -> &'static str {
        match self {
            Self::Actpass => "actpass",
            Self::Active => "active",
            Self::Passive => "passive",
        }
    }

    /// Parse from SDP `setup` value.
    pub fn from_sdp_str(s: &str) -> Result<Self, WebRtcError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "actpass" => Ok(Self::Actpass),
            "active" => Ok(Self::Active),
            "passive" => Ok(Self::Passive),
            other => Err(WebRtcError::SdpError(format!(
                "invalid DTLS setup value '{other}'"
            ))),
        }
    }

    /// Negotiate answerer `setup` attribute from offerer's `setup` (RFC 5763 §5).
    #[must_use]
    pub fn negotiate_answer(offer: Self, prefer_active: bool) -> Self {
        match offer {
            Self::Actpass => {
                if prefer_active {
                    Self::Active
                } else {
                    Self::Passive
                }
            }
            Self::Active => Self::Passive,
            Self::Passive => Self::Active,
        }
    }
}

/// DTLS certificate fingerprint (`a=fingerprint:sha-256 AA:BB:...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DtlsFingerprint {
    /// Hash algorithm name (lowercase, e.g. `"sha-256"`).
    pub algorithm: String,
    /// Raw digest bytes (32 bytes for SHA-256).
    pub value: Vec<u8>,
}

impl DtlsFingerprint {
    /// Create a SHA-256 fingerprint from a DER certificate blob.
    #[must_use]
    pub fn from_certificate_der(cert_der: &[u8]) -> Self {
        let digest = webrtc_sha256(cert_der);
        Self {
            algorithm: "sha-256".into(),
            value: digest.to_vec(),
        }
    }

    /// Create a fingerprint from an explicit algorithm and raw digest bytes.
    #[must_use]
    pub fn new(algorithm: impl Into<String>, value: Vec<u8>) -> Self {
        Self {
            algorithm: algorithm.into().to_ascii_lowercase(),
            value,
        }
    }

    /// Format as canonical SDP value: `"sha-256 XX:YY:..."`.
    #[must_use]
    pub fn to_sdp_value(&self) -> String {
        let hex_parts: Vec<String> = self.value.iter().map(|b| format!("{b:02X}")).collect();
        format!("{} {}", self.algorithm, hex_parts.join(":"))
    }

    /// Parse an SDP `fingerprint` attribute value.
    pub fn from_sdp_value(raw: &str) -> Result<Self, WebRtcError> {
        let mut parts = raw.split_whitespace();
        let alg = parts
            .next()
            .ok_or_else(|| WebRtcError::SdpError("missing fingerprint algorithm".into()))?
            .to_ascii_lowercase();
        let hex_str = parts
            .next()
            .ok_or_else(|| WebRtcError::SdpError("missing fingerprint hex bytes".into()))?;
        let mut bytes = Vec::new();
        for pair in hex_str.split(':') {
            if pair.len() != 2 {
                return Err(WebRtcError::SdpError(format!(
                    "invalid hex octet '{pair}' in DTLS fingerprint"
                )));
            }
            let b = u8::from_str_radix(pair, 16).map_err(|_| {
                WebRtcError::SdpError(format!("invalid hex byte '{pair}' in DTLS fingerprint"))
            })?;
            bytes.push(b);
        }
        if bytes.is_empty() {
            return Err(WebRtcError::SdpError("empty DTLS fingerprint".into()));
        }
        Ok(Self {
            algorithm: alg,
            value: bytes,
        })
    }

    /// Constant-time comparison against another fingerprint.
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        self.algorithm.eq_ignore_ascii_case(&other.algorithm) && ct_eq(&self.value, &other.value)
    }
}

/// RTP codec description assembled from `rtpmap`, `fmtp`, and `rtcp-fb`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtpCodecParam {
    /// Dynamic or static RTP payload type (0..=127).
    pub payload_type: u8,
    /// Encoding name (e.g. `"opus"`, `"VP8"`, `"H264"`, `"AV1"`).
    pub encoding_name: String,
    /// RTP clock rate in Hz (e.g. `48000`, `90000`).
    pub clock_rate: u32,
    /// Optional channel count (e.g. `Some(2)` for Opus stereo).
    pub channels: Option<u8>,
    /// Optional `a=fmtp:<pt> <params>` string.
    pub fmtp: Option<String>,
    /// List of `a=rtcp-fb:<pt> <feedback>` tokens (e.g. `"nack"`, `"nack pli"`, `"goog-remb"`).
    pub rtcp_fb: Vec<String>,
}

impl RtpCodecParam {
    /// Create a new `RtpCodecParam`.
    #[must_use]
    pub fn new(
        payload_type: u8,
        encoding_name: impl Into<String>,
        clock_rate: u32,
        channels: Option<u8>,
    ) -> Self {
        Self {
            payload_type,
            encoding_name: encoding_name.into(),
            clock_rate,
            channels,
            fmtp: None,
            rtcp_fb: Vec::new(),
        }
    }

    /// Builder method to attach `fmtp` parameters.
    #[must_use]
    pub fn with_fmtp(mut self, fmtp: impl Into<String>) -> Self {
        self.fmtp = Some(fmtp.into());
        self
    }

    /// Builder method to attach an `rtcp-fb` feedback mechanism.
    #[must_use]
    pub fn with_rtcp_fb(mut self, fb: impl Into<String>) -> Self {
        self.rtcp_fb.push(fb.into());
        self
    }

    /// True if two codecs match in encoding name (case-insensitive), clock
    /// rate, and channel count.
    #[must_use]
    pub fn is_compatible_with(&self, other: &Self) -> bool {
        self.encoding_name.eq_ignore_ascii_case(&other.encoding_name)
            && self.clock_rate == other.clock_rate
            && self.channels == other.channels
    }
}

/// SSRC metadata aggregated from `a=ssrc:<ssrc> <attr>:<value>` lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsrcInfo {
    /// 32-bit RTP SSRC.
    pub ssrc: u32,
    /// `cname` attribute.
    pub cname: Option<String>,
    /// `msid` attribute (`<stream_id> <track_id>`).
    pub msid: Option<String>,
    /// Legacy `mslabel` attribute.
    pub mslabel: Option<String>,
    /// Legacy `label` attribute.
    pub label: Option<String>,
}

/// Parsed SDP `a=` attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SdpAttribute {
    /// `a=group:<semantics> <mid1> <mid2> ...` (e.g. `BUNDLE`).
    Group { semantics: String, mids: Vec<String> },
    /// `a=ice-ufrag:<ufrag>`.
    IceUfrag(String),
    /// `a=ice-pwd:<pwd>`.
    IcePwd(String),
    /// `a=ice-options:<opt1> <opt2> ...` (e.g. `trickle`).
    IceOptions(Vec<String>),
    /// `a=fingerprint:<alg> <hex>`.
    Fingerprint(DtlsFingerprint),
    /// `a=setup:<actpass|active|passive>`.
    Setup(DtlsSetup),
    /// `a=mid:<mid>`.
    Mid(String),
    /// `a=msid:<stream_id> [<track_id>]`.
    Msid {
        stream_id: String,
        track_id: Option<String>,
    },
    /// `a=msid-semantic:<semantic> <tokens...>`.
    MsidSemantic {
        semantic: String,
        tokens: Vec<String>,
    },
    /// `a=rtcp-mux`.
    RtcpMux,
    /// `a=rtcp-rsize`.
    RtcpRsize,
    /// `a=sendrecv|sendonly|recvonly|inactive`.
    Direction(SdpDirection),
    /// `a=rtpmap:<pt> <encoding>/<clock>[/<channels>]`.
    RtpMap {
        pt: u8,
        encoding_name: String,
        clock_rate: u32,
        channels: Option<u8>,
    },
    /// `a=fmtp:<pt> <params>`.
    Fmtp { pt: u8, params: String },
    /// `a=rtcp-fb:<pt> <feedback>`.
    RtcpFb { pt: u8, feedback: String },
    /// `a=ssrc:<ssrc> <attr>[:<value>]`.
    Ssrc {
        ssrc: u32,
        attr: String,
        value: Option<String>,
    },
    /// `a=candidate:...`.
    Candidate(IceCandidate),
    /// `a=end-of-candidates`.
    EndOfCandidates,
    /// `a=sctp-port:<port>`.
    SctpPort(u16),
    /// `a=max-message-size:<bytes>`.
    MaxMessageSize(u64),
    /// `a=extmap:<id> <uri>`.
    ExtMap { id: u16, uri: String },
    /// Generic flag attribute (`a=<name>`).
    Flag(String),
    /// Generic key-value attribute (`a=<key>:<value>`).
    Value { key: String, value: String },
}

/// SDP `o=` origin line (RFC 8866 §5.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdpOrigin {
    pub username: String,
    pub session_id: String,
    pub session_version: u64,
    pub net_type: String,
    pub addr_type: String,
    pub unicast_address: String,
}

impl Default for SdpOrigin {
    fn default() -> Self {
        Self {
            username: "-".into(),
            session_id: "1000000000000000000".into(),
            session_version: 2,
            net_type: "IN".into(),
            addr_type: "IP4".into(),
            unicast_address: "127.0.0.1".into(),
        }
    }
}

/// SDP `c=` connection data line (RFC 8866 §5.7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdpConnection {
    pub net_type: String,
    pub addr_type: String,
    pub address: String,
}

impl Default for SdpConnection {
    fn default() -> Self {
        Self {
            net_type: "IN".into(),
            addr_type: "IP4".into(),
            address: "0.0.0.0".into(),
        }
    }
}

/// Media type in an SDP `m=` section.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SdpMediaKind {
    Audio,
    Video,
    Application,
    Other(String),
}

impl SdpMediaKind {
    /// Canonical lowercase SDP media token.
    #[must_use]
    pub fn as_sdp_str(&self) -> &str {
        match self {
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Application => "application",
            Self::Other(s) => s.as_str(),
        }
    }

    /// Parse from SDP `m=` first token.
    #[must_use]
    pub fn from_sdp_str(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "audio" => Self::Audio,
            "video" => Self::Video,
            "application" => Self::Application,
            other => Self::Other(other.to_string()),
        }
    }
}

/// An SDP media description (`m=` section).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdpMedia {
    /// Media kind (`audio`, `video`, `application`).
    pub kind: SdpMediaKind,
    /// Media port (`9` for WebRTC/ICE, `0` for rejected).
    pub port: u16,
    /// Transport protocol (e.g. `"UDP/TLS/RTP/SAVPF"`, `"UDP/DTLS/SCTP"`).
    pub protocol: String,
    /// Payload type list or `"webrtc-datachannel"`.
    pub formats: Vec<String>,
    /// Optional media-level `c=` line.
    pub connection: Option<SdpConnection>,
    /// Media identifier (`a=mid:<mid>`).
    pub mid: Option<String>,
    /// Media stream direction.
    pub direction: SdpDirection,
    /// Whether `a=rtcp-mux` is present.
    pub rtcp_mux: bool,
    /// Media-level ICE ufrag.
    pub ice_ufrag: Option<String>,
    /// Media-level ICE pwd.
    pub ice_pwd: Option<String>,
    /// Media-level ICE options (e.g. `["trickle"]`).
    pub ice_options: Vec<String>,
    /// Media-level DTLS fingerprint.
    pub fingerprint: Option<DtlsFingerprint>,
    /// Media-level DTLS setup role.
    pub setup: Option<DtlsSetup>,
    /// Negotiated or offered RTP codecs.
    pub codecs: Vec<RtpCodecParam>,
    /// SSRC entries.
    pub ssrcs: Vec<SsrcInfo>,
    /// ICE candidates attached to this media section.
    pub candidates: Vec<IceCandidate>,
    /// MediaStream IDs (`a=msid`).
    pub msids: Vec<(String, Option<String>)>,
    /// SCTP port (`a=sctp-port:5000`) for `application` sections.
    pub sctp_port: Option<u16>,
    /// Max SCTP message size (`a=max-message-size:262144`).
    pub max_message_size: Option<u64>,
    /// Additional / unparsed attributes preserved in order.
    pub extra_attributes: Vec<SdpAttribute>,
}

impl SdpMedia {
    /// Create a new WebRTC RTP media section (`UDP/TLS/RTP/SAVPF`).
    #[must_use]
    pub fn new_rtp(
        kind: SdpMediaKind,
        mid: impl Into<String>,
        direction: SdpDirection,
        codecs: Vec<RtpCodecParam>,
    ) -> Self {
        let formats = codecs.iter().map(|c| c.payload_type.to_string()).collect();
        Self {
            kind,
            port: 9,
            protocol: "UDP/TLS/RTP/SAVPF".into(),
            formats,
            connection: Some(SdpConnection::default()),
            mid: Some(mid.into()),
            direction,
            rtcp_mux: true,
            ice_ufrag: None,
            ice_pwd: None,
            ice_options: vec!["trickle".into()],
            fingerprint: None,
            setup: Some(DtlsSetup::Actpass),
            codecs,
            ssrcs: Vec::new(),
            candidates: Vec::new(),
            msids: Vec::new(),
            sctp_port: None,
            max_message_size: None,
            extra_attributes: Vec::new(),
        }
    }

    /// Create a new WebRTC SCTP DataChannel media section (`UDP/DTLS/SCTP`).
    #[must_use]
    pub fn new_datachannel(mid: impl Into<String>, sctp_port: u16, max_message_size: u64) -> Self {
        Self {
            kind: SdpMediaKind::Application,
            port: 9,
            protocol: "UDP/DTLS/SCTP".into(),
            formats: vec!["webrtc-datachannel".into()],
            connection: Some(SdpConnection::default()),
            mid: Some(mid.into()),
            direction: SdpDirection::SendRecv,
            rtcp_mux: false,
            ice_ufrag: None,
            ice_pwd: None,
            ice_options: vec!["trickle".into()],
            fingerprint: None,
            setup: Some(DtlsSetup::Actpass),
            codecs: Vec::new(),
            ssrcs: Vec::new(),
            candidates: Vec::new(),
            msids: Vec::new(),
            sctp_port: Some(sctp_port),
            max_message_size: Some(max_message_size),
            extra_attributes: Vec::new(),
        }
    }

    /// Return `true` if this media section is rejected (`port == 0`).
    #[must_use]
    pub fn is_rejected(&self) -> bool {
        self.port == 0
    }
}

/// Complete RFC 8866 SDP session description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdpSession {
    /// SDP protocol version (always `0`).
    pub version: u8,
    /// Session origin (`o=`).
    pub origin: SdpOrigin,
    /// Session name (`s=`).
    pub session_name: String,
    /// Optional session-level connection data (`c=`).
    pub connection: Option<SdpConnection>,
    /// Session timing (`t=<start> <stop>`).
    pub timing: (u64, u64),
    /// BUNDLE group mids (`a=group:BUNDLE ...`).
    pub bundle_mids: Vec<String>,
    /// Session-level ICE ufrag.
    pub ice_ufrag: Option<String>,
    /// Session-level ICE pwd.
    pub ice_pwd: Option<String>,
    /// Session-level ICE options.
    pub ice_options: Vec<String>,
    /// Session-level DTLS fingerprint.
    pub fingerprint: Option<DtlsFingerprint>,
    /// Session-level DTLS setup role.
    pub setup: Option<DtlsSetup>,
    /// Session-level `msid-semantic` (e.g. `"WMS *"`).
    pub msid_semantic: Option<String>,
    /// Extra session-level attributes.
    pub extra_attributes: Vec<SdpAttribute>,
    /// Media sections (`m=`).
    pub media: Vec<SdpMedia>,
}

impl Default for SdpSession {
    fn default() -> Self {
        Self {
            version: 0,
            origin: SdpOrigin::default(),
            session_name: "-".into(),
            connection: None,
            timing: (0, 0),
            bundle_mids: Vec::new(),
            ice_ufrag: None,
            ice_pwd: None,
            ice_options: Vec::new(),
            fingerprint: None,
            setup: None,
            msid_semantic: Some("WMS *".into()),
            extra_attributes: Vec::new(),
            media: Vec::new(),
        }
    }
}

impl SdpSession {
    /// Retrieve the effective ICE `(ufrag, pwd)` for a given media index,
    /// falling back from media-level to session-level attributes.
    #[must_use]
    pub fn effective_ice_credentials(&self, media_idx: usize) -> Option<(&str, &str)> {
        let m = self.media.get(media_idx);
        let ufrag = m
            .and_then(|mm| mm.ice_ufrag.as_deref())
            .or(self.ice_ufrag.as_deref())?;
        let pwd = m
            .and_then(|mm| mm.ice_pwd.as_deref())
            .or(self.ice_pwd.as_deref())?;
        Some((ufrag, pwd))
    }

    /// Retrieve the effective DTLS fingerprint for a given media index.
    #[must_use]
    pub fn effective_fingerprint(&self, media_idx: usize) -> Option<&DtlsFingerprint> {
        self.media
            .get(media_idx)
            .and_then(|m| m.fingerprint.as_ref())
            .or(self.fingerprint.as_ref())
    }

    /// Retrieve the effective DTLS setup role for a given media index.
    #[must_use]
    pub fn effective_setup(&self, media_idx: usize) -> Option<DtlsSetup> {
        self.media
            .get(media_idx)
            .and_then(|m| m.setup)
            .or(self.setup)
    }

    /// Find a media section by its `mid`.
    #[must_use]
    pub fn media_by_mid(&self, mid: &str) -> Option<&SdpMedia> {
        self.media.iter().find(|m| m.mid.as_deref() == Some(mid))
    }

    /// Serialize this session to canonical RFC 8866 SDP text (`\r\n` endings).
    #[must_use]
    pub fn to_sdp_string(&self) -> String {
        SdpParser::serialize(self)
    }
}

/// Local capabilities used to generate an RFC 3264 SDP Answer to an Offer.
#[derive(Debug, Clone)]
pub struct SdpLocalCapabilities {
    /// Local ICE ufrag.
    pub ice_ufrag: String,
    /// Local ICE pwd.
    pub ice_pwd: String,
    /// Local DTLS certificate fingerprint.
    pub fingerprint: DtlsFingerprint,
    /// Whether the answerer prefers `setup:active` (DTLS client) when offered `actpass`.
    pub prefer_dtls_active: bool,
    /// Supported audio codecs in preference order.
    pub audio_codecs: Vec<RtpCodecParam>,
    /// Supported video codecs in preference order.
    pub video_codecs: Vec<RtpCodecParam>,
    /// Supported audio direction capability.
    pub audio_direction: SdpDirection,
    /// Supported video direction capability.
    pub video_direction: SdpDirection,
    /// Whether SCTP DataChannel (`application`) is supported.
    pub support_datachannel: bool,
    /// Local SCTP port (default 5000).
    pub sctp_port: u16,
    /// Local max SCTP message size (default 262144).
    pub max_message_size: u64,
    /// Local ICE candidates to attach to the answer.
    pub candidates: Vec<IceCandidate>,
}

/// RFC 8866 SDP parser, canonical serializer, and RFC 3264 offer/answer engine.
pub struct SdpParser;

impl SdpParser {
    /// Parse an SDP text payload (accepting `\r\n` or `\n` line endings).
    pub fn parse(input: &str) -> Result<SdpSession, WebRtcError> {
        let mut session = SdpSession {
            msid_semantic: None,
            ..SdpSession::default()
        };
        let mut seen_version = false;
        let mut current_media: Option<SdpMedia> = None;

        for raw_line in input.lines() {
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            if line.len() < 2 || line.as_bytes()[1] != b'=' {
                return Err(WebRtcError::SdpError(format!(
                    "malformed SDP line: '{line}'"
                )));
            }
            let kind = line.as_bytes()[0] as char;
            let val = &line[2..];

            match kind {
                'v' => {
                    let v: u8 = val.trim().parse().map_err(|_| {
                        WebRtcError::SdpError(format!("invalid SDP version '{val}'"))
                    })?;
                    if v != 0 {
                        return Err(WebRtcError::SdpError(format!(
                            "unsupported SDP version {v}"
                        )));
                    }
                    session.version = v;
                    seen_version = true;
                }
                'o' => {
                    let toks: Vec<&str> = val.split_whitespace().collect();
                    if toks.len() != 6 {
                        return Err(WebRtcError::SdpError(format!(
                            "invalid o= line: '{val}'"
                        )));
                    }
                    let ver: u64 = toks[2].parse().map_err(|_| {
                        WebRtcError::SdpError(format!("invalid o= session version '{}'", toks[2]))
                    })?;
                    session.origin = SdpOrigin {
                        username: toks[0].into(),
                        session_id: toks[1].into(),
                        session_version: ver,
                        net_type: toks[3].into(),
                        addr_type: toks[4].into(),
                        unicast_address: toks[5].into(),
                    };
                }
                's' => {
                    session.session_name = val.to_string();
                }
                'c' => {
                    let toks: Vec<&str> = val.split_whitespace().collect();
                    if toks.len() != 3 {
                        return Err(WebRtcError::SdpError(format!(
                            "invalid c= line: '{val}'"
                        )));
                    }
                    let conn = SdpConnection {
                        net_type: toks[0].into(),
                        addr_type: toks[1].into(),
                        address: toks[2].into(),
                    };
                    if let Some(ref mut m) = current_media {
                        m.connection = Some(conn);
                    } else {
                        session.connection = Some(conn);
                    }
                }
                't' => {
                    let toks: Vec<&str> = val.split_whitespace().collect();
                    if toks.len() != 2 {
                        return Err(WebRtcError::SdpError(format!(
                            "invalid t= line: '{val}'"
                        )));
                    }
                    let start: u64 = toks[0].parse().unwrap_or(0);
                    let stop: u64 = toks[1].parse().unwrap_or(0);
                    session.timing = (start, stop);
                }
                'm' => {
                    if let Some(m) = current_media.take() {
                        session.media.push(m);
                    }
                    let toks: Vec<&str> = val.split_whitespace().collect();
                    if toks.len() < 4 {
                        return Err(WebRtcError::SdpError(format!(
                            "invalid m= line: '{val}'"
                        )));
                    }
                    let port: u16 = toks[1].parse().map_err(|_| {
                        WebRtcError::SdpError(format!("invalid m= port '{}'", toks[1]))
                    })?;
                    current_media = Some(SdpMedia {
                        kind: SdpMediaKind::from_sdp_str(toks[0]),
                        port,
                        protocol: toks[2].to_string(),
                        formats: toks[3..].iter().map(|s| (*s).to_string()).collect(),
                        connection: None,
                        mid: None,
                        direction: SdpDirection::SendRecv,
                        rtcp_mux: false,
                        ice_ufrag: None,
                        ice_pwd: None,
                        ice_options: Vec::new(),
                        fingerprint: None,
                        setup: None,
                        codecs: Vec::new(),
                        ssrcs: Vec::new(),
                        candidates: Vec::new(),
                        msids: Vec::new(),
                        sctp_port: None,
                        max_message_size: None,
                        extra_attributes: Vec::new(),
                    });
                }
                'a' => {
                    let attr = Self::parse_attribute(val)?;
                    if let Some(ref mut m) = current_media {
                        Self::apply_media_attribute(m, attr);
                    } else {
                        Self::apply_session_attribute(&mut session, attr);
                    }
                }
                _ => {
                    // Ignore optional lines like i=, u=, e=, p=, b=, z=, k=.
                }
            }
        }

        if let Some(m) = current_media.take() {
            session.media.push(m);
        }
        if !seen_version {
            return Err(WebRtcError::SdpError("missing required v=0 line".into()));
        }
        Ok(session)
    }

    fn parse_attribute(val: &str) -> Result<SdpAttribute, WebRtcError> {
        if let Some(dir) = SdpDirection::from_sdp_str(val) {
            return Ok(SdpAttribute::Direction(dir));
        }
        if val == "rtcp-mux" {
            return Ok(SdpAttribute::RtcpMux);
        }
        if val == "rtcp-rsize" {
            return Ok(SdpAttribute::RtcpRsize);
        }
        if val == "end-of-candidates" {
            return Ok(SdpAttribute::EndOfCandidates);
        }

        let Some((key, rest)) = val.split_once(':') else {
            return Ok(SdpAttribute::Flag(val.to_string()));
        };

        match key {
            "group" => {
                let mut toks = rest.split_whitespace();
                let semantics = toks
                    .next()
                    .ok_or_else(|| WebRtcError::SdpError("empty a=group".into()))?
                    .to_string();
                let mids = toks.map(str::to_string).collect();
                Ok(SdpAttribute::Group { semantics, mids })
            }
            "ice-ufrag" => Ok(SdpAttribute::IceUfrag(rest.trim().to_string())),
            "ice-pwd" => Ok(SdpAttribute::IcePwd(rest.trim().to_string())),
            "ice-options" => Ok(SdpAttribute::IceOptions(
                rest.split_whitespace().map(str::to_string).collect(),
            )),
            "fingerprint" => Ok(SdpAttribute::Fingerprint(
                DtlsFingerprint::from_sdp_value(rest)?,
            )),
            "setup" => Ok(SdpAttribute::Setup(DtlsSetup::from_sdp_str(rest)?)),
            "mid" => Ok(SdpAttribute::Mid(rest.trim().to_string())),
            "msid" => {
                let mut toks = rest.split_whitespace();
                let stream_id = toks
                    .next()
                    .ok_or_else(|| WebRtcError::SdpError("empty a=msid".into()))?
                    .to_string();
                let track_id = toks.next().map(str::to_string);
                Ok(SdpAttribute::Msid {
                    stream_id,
                    track_id,
                })
            }
            "msid-semantic" => {
                let mut toks = rest.split_whitespace();
                let semantic = toks.next().unwrap_or("WMS").to_string();
                let tokens = toks.map(str::to_string).collect();
                Ok(SdpAttribute::MsidSemantic { semantic, tokens })
            }
            "rtpmap" => {
                let (pt_str, codec_str) = rest.split_once(' ').ok_or_else(|| {
                    WebRtcError::SdpError(format!("malformed a=rtpmap:{rest}"))
                })?;
                let pt: u8 = pt_str.parse().map_err(|_| {
                    WebRtcError::SdpError(format!("invalid rtpmap payload type '{pt_str}'"))
                })?;
                let parts: Vec<&str> = codec_str.trim().split('/').collect();
                if parts.len() < 2 {
                    return Err(WebRtcError::SdpError(format!(
                        "malformed rtpmap codec '{codec_str}'"
                    )));
                }
                let encoding_name = parts[0].to_string();
                let clock_rate: u32 = parts[1].parse().map_err(|_| {
                    WebRtcError::SdpError(format!("invalid rtpmap clock rate '{}'", parts[1]))
                })?;
                let channels = if parts.len() >= 3 {
                    Some(parts[2].parse().map_err(|_| {
                        WebRtcError::SdpError(format!("invalid rtpmap channels '{}'", parts[2]))
                    })?)
                } else {
                    None
                };
                Ok(SdpAttribute::RtpMap {
                    pt,
                    encoding_name,
                    clock_rate,
                    channels,
                })
            }
            "fmtp" => {
                let (pt_str, params) = rest.split_once(' ').ok_or_else(|| {
                    WebRtcError::SdpError(format!("malformed a=fmtp:{rest}"))
                })?;
                let pt: u8 = pt_str.parse().map_err(|_| {
                    WebRtcError::SdpError(format!("invalid fmtp payload type '{pt_str}'"))
                })?;
                Ok(SdpAttribute::Fmtp {
                    pt,
                    params: params.trim().to_string(),
                })
            }
            "rtcp-fb" => {
                let (pt_str, fb) = rest.split_once(' ').ok_or_else(|| {
                    WebRtcError::SdpError(format!("malformed a=rtcp-fb:{rest}"))
                })?;
                let pt: u8 = pt_str.parse().map_err(|_| {
                    WebRtcError::SdpError(format!("invalid rtcp-fb payload type '{pt_str}'"))
                })?;
                Ok(SdpAttribute::RtcpFb {
                    pt,
                    feedback: fb.trim().to_string(),
                })
            }
            "ssrc" => {
                let (ssrc_str, attr_part) = rest.split_once(' ').ok_or_else(|| {
                    WebRtcError::SdpError(format!("malformed a=ssrc:{rest}"))
                })?;
                let ssrc: u32 = ssrc_str.parse().map_err(|_| {
                    WebRtcError::SdpError(format!("invalid ssrc '{ssrc_str}'"))
                })?;
                let (attr, value) = match attr_part.split_once(':') {
                    Some((k, v)) => (k.to_string(), Some(v.to_string())),
                    None => (attr_part.to_string(), None),
                };
                Ok(SdpAttribute::Ssrc { ssrc, attr, value })
            }
            "candidate" => Ok(SdpAttribute::Candidate(IceCandidate::from_sdp_value(rest)?)),
            "sctp-port" => {
                let port: u16 = rest.trim().parse().map_err(|_| {
                    WebRtcError::SdpError(format!("invalid sctp-port '{rest}'"))
                })?;
                Ok(SdpAttribute::SctpPort(port))
            }
            "max-message-size" => {
                let size: u64 = rest.trim().parse().map_err(|_| {
                    WebRtcError::SdpError(format!("invalid max-message-size '{rest}'"))
                })?;
                Ok(SdpAttribute::MaxMessageSize(size))
            }
            "extmap" => {
                let (id_part, uri) = rest.split_once(' ').ok_or_else(|| {
                    WebRtcError::SdpError(format!("malformed a=extmap:{rest}"))
                })?;
                let id_num = id_part.split('/').next().unwrap_or(id_part);
                let id: u16 = id_num.parse().map_err(|_| {
                    WebRtcError::SdpError(format!("invalid extmap id '{id_part}'"))
                })?;
                Ok(SdpAttribute::ExtMap {
                    id,
                    uri: uri.trim().to_string(),
                })
            }
            _ => Ok(SdpAttribute::Value {
                key: key.to_string(),
                value: rest.to_string(),
            }),
        }
    }

    fn apply_session_attribute(session: &mut SdpSession, attr: SdpAttribute) {
        match attr {
            SdpAttribute::Group {
                ref semantics,
                ref mids,
            } if semantics == "BUNDLE" => {
                session.bundle_mids = mids.clone();
            }
            SdpAttribute::IceUfrag(u) => session.ice_ufrag = Some(u),
            SdpAttribute::IcePwd(p) => session.ice_pwd = Some(p),
            SdpAttribute::IceOptions(opts) => session.ice_options = opts,
            SdpAttribute::Fingerprint(fp) => session.fingerprint = Some(fp),
            SdpAttribute::Setup(setup) => session.setup = Some(setup),
            SdpAttribute::MsidSemantic { semantic, tokens } => {
                let joined = if tokens.is_empty() {
                    semantic
                } else {
                    format!("{semantic} {}", tokens.join(" "))
                };
                session.msid_semantic = Some(joined);
            }
            other => session.extra_attributes.push(other),
        }
    }

    fn apply_media_attribute(media: &mut SdpMedia, attr: SdpAttribute) {
        match attr {
            SdpAttribute::Mid(mid) => media.mid = Some(mid),
            SdpAttribute::Direction(dir) => media.direction = dir,
            SdpAttribute::RtcpMux => media.rtcp_mux = true,
            SdpAttribute::IceUfrag(u) => media.ice_ufrag = Some(u),
            SdpAttribute::IcePwd(p) => media.ice_pwd = Some(p),
            SdpAttribute::IceOptions(opts) => media.ice_options = opts,
            SdpAttribute::Fingerprint(fp) => media.fingerprint = Some(fp),
            SdpAttribute::Setup(setup) => media.setup = Some(setup),
            SdpAttribute::Candidate(c) => media.candidates.push(c),
            SdpAttribute::Msid {
                stream_id,
                track_id,
            } => media.msids.push((stream_id, track_id)),
            SdpAttribute::SctpPort(port) => media.sctp_port = Some(port),
            SdpAttribute::MaxMessageSize(sz) => media.max_message_size = Some(sz),
            SdpAttribute::RtpMap {
                pt,
                encoding_name,
                clock_rate,
                channels,
            } => {
                if let Some(existing) = media.codecs.iter_mut().find(|c| c.payload_type == pt) {
                    existing.encoding_name = encoding_name;
                    existing.clock_rate = clock_rate;
                    existing.channels = channels;
                } else {
                    media.codecs.push(RtpCodecParam::new(
                        pt,
                        encoding_name,
                        clock_rate,
                        channels,
                    ));
                }
            }
            SdpAttribute::Fmtp { pt, params } => {
                if let Some(existing) = media.codecs.iter_mut().find(|c| c.payload_type == pt) {
                    existing.fmtp = Some(params);
                } else {
                    let mut c = RtpCodecParam::new(pt, "", 0, None);
                    c.fmtp = Some(params);
                    media.codecs.push(c);
                }
            }
            SdpAttribute::RtcpFb { pt, feedback } => {
                if let Some(existing) = media.codecs.iter_mut().find(|c| c.payload_type == pt) {
                    existing.rtcp_fb.push(feedback);
                } else {
                    let mut c = RtpCodecParam::new(pt, "", 0, None);
                    c.rtcp_fb.push(feedback);
                    media.codecs.push(c);
                }
            }
            SdpAttribute::Ssrc { ssrc, attr, value } => {
                let entry = if let Some(e) = media.ssrcs.iter_mut().find(|s| s.ssrc == ssrc) {
                    e
                } else {
                    media.ssrcs.push(SsrcInfo {
                        ssrc,
                        cname: None,
                        msid: None,
                        mslabel: None,
                        label: None,
                    });
                    media.ssrcs.last_mut().expect("just pushed")
                };
                match attr.as_str() {
                    "cname" => entry.cname = value,
                    "msid" => entry.msid = value,
                    "mslabel" => entry.mslabel = value,
                    "label" => entry.label = value,
                    _ => {}
                }
            }
            other => media.extra_attributes.push(other),
        }
    }

    /// Serialize an `SdpSession` to canonical RFC 8866 SDP with `\r\n` endings.
    #[must_use]
    pub fn serialize(session: &SdpSession) -> String {
        let mut out = String::new();
        out.push_str(&format!("v={}\r\n", session.version));
        out.push_str(&format!(
            "o={} {} {} {} {} {}\r\n",
            session.origin.username,
            session.origin.session_id,
            session.origin.session_version,
            session.origin.net_type,
            session.origin.addr_type,
            session.origin.unicast_address
        ));
        out.push_str(&format!("s={}\r\n", session.session_name));
        if let Some(ref c) = session.connection {
            out.push_str(&format!("c={} {} {}\r\n", c.net_type, c.addr_type, c.address));
        }
        out.push_str(&format!("t={} {}\r\n", session.timing.0, session.timing.1));
        if !session.bundle_mids.is_empty() {
            out.push_str(&format!(
                "a=group:BUNDLE {}\r\n",
                session.bundle_mids.join(" ")
            ));
        }
        if let Some(ref sem) = session.msid_semantic {
            out.push_str(&format!("a=msid-semantic:{sem}\r\n"));
        }
        if let Some(ref u) = session.ice_ufrag {
            out.push_str(&format!("a=ice-ufrag:{u}\r\n"));
        }
        if let Some(ref p) = session.ice_pwd {
            out.push_str(&format!("a=ice-pwd:{p}\r\n"));
        }
        if !session.ice_options.is_empty() {
            out.push_str(&format!(
                "a=ice-options:{}\r\n",
                session.ice_options.join(" ")
            ));
        }
        if let Some(ref fp) = session.fingerprint {
            out.push_str(&format!("a=fingerprint:{}\r\n", fp.to_sdp_value()));
        }
        if let Some(setup) = session.setup {
            out.push_str(&format!("a=setup:{}\r\n", setup.as_sdp_str()));
        }
        for attr in &session.extra_attributes {
            Self::serialize_extra_attr(&mut out, attr);
        }

        for m in &session.media {
            out.push_str(&format!(
                "m={} {} {} {}\r\n",
                m.kind.as_sdp_str(),
                m.port,
                m.protocol,
                m.formats.join(" ")
            ));
            if let Some(ref c) = m.connection {
                out.push_str(&format!("c={} {} {}\r\n", c.net_type, c.addr_type, c.address));
            }
            if let Some(ref u) = m.ice_ufrag {
                out.push_str(&format!("a=ice-ufrag:{u}\r\n"));
            }
            if let Some(ref p) = m.ice_pwd {
                out.push_str(&format!("a=ice-pwd:{p}\r\n"));
            }
            if !m.ice_options.is_empty() {
                out.push_str(&format!("a=ice-options:{}\r\n", m.ice_options.join(" ")));
            }
            if let Some(ref fp) = m.fingerprint {
                out.push_str(&format!("a=fingerprint:{}\r\n", fp.to_sdp_value()));
            }
            if let Some(setup) = m.setup {
                out.push_str(&format!("a=setup:{}\r\n", setup.as_sdp_str()));
            }
            if let Some(ref mid) = m.mid {
                out.push_str(&format!("a=mid:{mid}\r\n"));
            }
            for (stream_id, track_id) in &m.msids {
                if let Some(tid) = track_id {
                    out.push_str(&format!("a=msid:{stream_id} {tid}\r\n"));
                } else {
                    out.push_str(&format!("a=msid:{stream_id}\r\n"));
                }
            }
            if m.kind != SdpMediaKind::Application {
                out.push_str(&format!("a={}\r\n", m.direction.as_sdp_str()));
            }
            if m.rtcp_mux {
                out.push_str("a=rtcp-mux\r\n");
            }
            if let Some(port) = m.sctp_port {
                out.push_str(&format!("a=sctp-port:{port}\r\n"));
            }
            if let Some(sz) = m.max_message_size {
                out.push_str(&format!("a=max-message-size:{sz}\r\n"));
            }
            for codec in &m.codecs {
                if let Some(ch) = codec.channels {
                    out.push_str(&format!(
                        "a=rtpmap:{} {}/{}/{}\r\n",
                        codec.payload_type, codec.encoding_name, codec.clock_rate, ch
                    ));
                } else {
                    out.push_str(&format!(
                        "a=rtpmap:{} {}/{}\r\n",
                        codec.payload_type, codec.encoding_name, codec.clock_rate
                    ));
                }
                if let Some(ref fmtp) = codec.fmtp {
                    out.push_str(&format!("a=fmtp:{} {fmtp}\r\n", codec.payload_type));
                }
                for fb in &codec.rtcp_fb {
                    out.push_str(&format!("a=rtcp-fb:{} {fb}\r\n", codec.payload_type));
                }
            }
            for ssrc in &m.ssrcs {
                if let Some(ref cname) = ssrc.cname {
                    out.push_str(&format!("a=ssrc:{} cname:{cname}\r\n", ssrc.ssrc));
                }
                if let Some(ref msid) = ssrc.msid {
                    out.push_str(&format!("a=ssrc:{} msid:{msid}\r\n", ssrc.ssrc));
                }
                if let Some(ref mslabel) = ssrc.mslabel {
                    out.push_str(&format!("a=ssrc:{} mslabel:{mslabel}\r\n", ssrc.ssrc));
                }
                if let Some(ref label) = ssrc.label {
                    out.push_str(&format!("a=ssrc:{} label:{label}\r\n", ssrc.ssrc));
                }
            }
            for cand in &m.candidates {
                out.push_str(&format!("a=candidate:{}\r\n", cand.to_sdp_value()));
            }
            for attr in &m.extra_attributes {
                Self::serialize_extra_attr(&mut out, attr);
            }
        }
        out
    }

    fn serialize_extra_attr(out: &mut String, attr: &SdpAttribute) {
        match attr {
            SdpAttribute::RtcpRsize => out.push_str("a=rtcp-rsize\r\n"),
            SdpAttribute::EndOfCandidates => out.push_str("a=end-of-candidates\r\n"),
            SdpAttribute::ExtMap { id, uri } => out.push_str(&format!("a=extmap:{id} {uri}\r\n")),
            SdpAttribute::Flag(name) => out.push_str(&format!("a={name}\r\n")),
            SdpAttribute::Value { key, value } => out.push_str(&format!("a={key}:{value}\r\n")),
            SdpAttribute::Group { semantics, mids } => {
                out.push_str(&format!("a=group:{semantics} {}\r\n", mids.join(" ")));
            }
            _ => {}
        }
    }

    /// Negotiate an RFC 3264 / RFC 8843 SDP Answer from a remote `offer` and
    /// `local` capabilities.
    pub fn create_answer(
        offer: &SdpSession,
        local: &SdpLocalCapabilities,
    ) -> Result<SdpSession, WebRtcError> {
        if offer.media.is_empty() {
            return Err(WebRtcError::SdpError(
                "offer contains no media sections".into(),
            ));
        }

        let mut answer = SdpSession {
            version: 0,
            origin: SdpOrigin {
                session_version: offer.origin.session_version.saturating_add(1),
                ..SdpOrigin::default()
            },
            session_name: "-".into(),
            connection: None,
            timing: (0, 0),
            bundle_mids: Vec::new(),
            ice_ufrag: Some(local.ice_ufrag.clone()),
            ice_pwd: Some(local.ice_pwd.clone()),
            ice_options: vec!["trickle".into()],
            fingerprint: Some(local.fingerprint.clone()),
            setup: None,
            msid_semantic: Some("WMS *".into()),
            extra_attributes: Vec::new(),
            media: Vec::new(),
        };

        let mut accepted_mids = BTreeSet::new();

        for (idx, offer_m) in offer.media.iter().enumerate() {
            let offer_setup = offer.effective_setup(idx).unwrap_or(DtlsSetup::Actpass);
            let answer_setup = DtlsSetup::negotiate_answer(offer_setup, local.prefer_dtls_active);

            let mut ans_m = match offer_m.kind {
                SdpMediaKind::Audio | SdpMediaKind::Video => {
                    let (local_codecs, local_dir) = if offer_m.kind == SdpMediaKind::Audio {
                        (&local.audio_codecs, local.audio_direction)
                    } else {
                        (&local.video_codecs, local.video_direction)
                    };

                    // Intersect codecs preserving offer payload types (RFC 3264 §6.1).
                    let mut matched_codecs = Vec::new();
                    for oc in &offer_m.codecs {
                        if let Some(lc) = local_codecs.iter().find(|c| c.is_compatible_with(oc)) {
                            let intersected_fb: Vec<String> = oc
                                .rtcp_fb
                                .iter()
                                .filter(|fb| {
                                    lc.rtcp_fb.iter().any(|lfb| lfb.eq_ignore_ascii_case(fb))
                                })
                                .cloned()
                                .collect();
                            matched_codecs.push(RtpCodecParam {
                                payload_type: oc.payload_type,
                                encoding_name: oc.encoding_name.clone(),
                                clock_rate: oc.clock_rate,
                                channels: oc.channels,
                                fmtp: lc.fmtp.clone().or_else(|| oc.fmtp.clone()),
                                rtcp_fb: intersected_fb,
                            });
                        }
                    }

                    if matched_codecs.is_empty() || offer_m.is_rejected() {
                        SdpMedia {
                            kind: offer_m.kind.clone(),
                            port: 0,
                            protocol: offer_m.protocol.clone(),
                            formats: offer_m
                                .formats
                                .first()
                                .cloned()
                                .map_or_else(|| vec!["0".into()], |f| vec![f]),
                            connection: Some(SdpConnection::default()),
                            mid: offer_m.mid.clone(),
                            direction: SdpDirection::Inactive,
                            rtcp_mux: false,
                            ice_ufrag: Some(local.ice_ufrag.clone()),
                            ice_pwd: Some(local.ice_pwd.clone()),
                            ice_options: vec!["trickle".into()],
                            fingerprint: Some(local.fingerprint.clone()),
                            setup: Some(answer_setup),
                            codecs: Vec::new(),
                            ssrcs: Vec::new(),
                            candidates: Vec::new(),
                            msids: Vec::new(),
                            sctp_port: None,
                            max_message_size: None,
                            extra_attributes: Vec::new(),
                        }
                    } else {
                        let formats = matched_codecs
                            .iter()
                            .map(|c| c.payload_type.to_string())
                            .collect();
                        let dir = SdpDirection::negotiate(offer_m.direction, local_dir);
                        SdpMedia {
                            kind: offer_m.kind.clone(),
                            port: 9,
                            protocol: offer_m.protocol.clone(),
                            formats,
                            connection: Some(SdpConnection::default()),
                            mid: offer_m.mid.clone(),
                            direction: dir,
                            rtcp_mux: offer_m.rtcp_mux,
                            ice_ufrag: Some(local.ice_ufrag.clone()),
                            ice_pwd: Some(local.ice_pwd.clone()),
                            ice_options: vec!["trickle".into()],
                            fingerprint: Some(local.fingerprint.clone()),
                            setup: Some(answer_setup),
                            codecs: matched_codecs,
                            ssrcs: Vec::new(),
                            candidates: local.candidates.clone(),
                            msids: Vec::new(),
                            sctp_port: None,
                            max_message_size: None,
                            extra_attributes: Vec::new(),
                        }
                    }
                }
                SdpMediaKind::Application => {
                    if !local.support_datachannel || offer_m.is_rejected() {
                        SdpMedia {
                            kind: SdpMediaKind::Application,
                            port: 0,
                            protocol: offer_m.protocol.clone(),
                            formats: offer_m.formats.clone(),
                            connection: Some(SdpConnection::default()),
                            mid: offer_m.mid.clone(),
                            direction: SdpDirection::Inactive,
                            rtcp_mux: false,
                            ice_ufrag: Some(local.ice_ufrag.clone()),
                            ice_pwd: Some(local.ice_pwd.clone()),
                            ice_options: vec!["trickle".into()],
                            fingerprint: Some(local.fingerprint.clone()),
                            setup: Some(answer_setup),
                            codecs: Vec::new(),
                            ssrcs: Vec::new(),
                            candidates: Vec::new(),
                            msids: Vec::new(),
                            sctp_port: None,
                            max_message_size: None,
                            extra_attributes: Vec::new(),
                        }
                    } else {
                        SdpMedia {
                            kind: SdpMediaKind::Application,
                            port: 9,
                            protocol: offer_m.protocol.clone(),
                            formats: offer_m.formats.clone(),
                            connection: Some(SdpConnection::default()),
                            mid: offer_m.mid.clone(),
                            direction: SdpDirection::SendRecv,
                            rtcp_mux: false,
                            ice_ufrag: Some(local.ice_ufrag.clone()),
                            ice_pwd: Some(local.ice_pwd.clone()),
                            ice_options: vec!["trickle".into()],
                            fingerprint: Some(local.fingerprint.clone()),
                            setup: Some(answer_setup),
                            codecs: Vec::new(),
                            ssrcs: Vec::new(),
                            candidates: local.candidates.clone(),
                            msids: Vec::new(),
                            sctp_port: Some(offer_m.sctp_port.unwrap_or(local.sctp_port)),
                            max_message_size: Some(
                                offer_m
                                    .max_message_size
                                    .map_or(local.max_message_size, |o| {
                                        o.min(local.max_message_size)
                                    }),
                            ),
                            extra_attributes: Vec::new(),
                        }
                    }
                }
                SdpMediaKind::Other(_) => SdpMedia {
                    kind: offer_m.kind.clone(),
                    port: 0,
                    protocol: offer_m.protocol.clone(),
                    formats: offer_m.formats.clone(),
                    connection: Some(SdpConnection::default()),
                    mid: offer_m.mid.clone(),
                    direction: SdpDirection::Inactive,
                    rtcp_mux: false,
                    ice_ufrag: Some(local.ice_ufrag.clone()),
                    ice_pwd: Some(local.ice_pwd.clone()),
                    ice_options: Vec::new(),
                    fingerprint: Some(local.fingerprint.clone()),
                    setup: Some(answer_setup),
                    codecs: Vec::new(),
                    ssrcs: Vec::new(),
                    candidates: Vec::new(),
                    msids: Vec::new(),
                    sctp_port: None,
                    max_message_size: None,
                    extra_attributes: Vec::new(),
                },
            };

            if !ans_m.is_rejected() {
                if let Some(ref mid) = ans_m.mid {
                    accepted_mids.insert(mid.clone());
                }
            } else {
                ans_m.candidates.clear();
            }
            answer.media.push(ans_m);
        }

        // Negotiate BUNDLE group: include only accepted mids present in offer's BUNDLE.
        if !offer.bundle_mids.is_empty() {
            answer.bundle_mids = offer
                .bundle_mids
                .iter()
                .filter(|mid| accepted_mids.contains(*mid))
                .cloned()
                .collect();
        }

        Ok(answer)
    }
}

// ============================================================================
// Section 4: DTLS 1.2 Record Framing & RFC 3711 SRTP/SRTCP + RTP/RTCP
// ============================================================================

/// DTLS 1.2 protocol version wire constant (`0xFEFD`).
pub const DTLS_VERSION_1_2: u16 = 0xFEFD;
/// DTLS 1.0 protocol version wire constant (`0xFEFF`).
pub const DTLS_VERSION_1_0: u16 = 0xFEFF;
/// DTLS record header size in bytes (RFC 6347 §4.1).
pub const DTLS_RECORD_HEADER_LEN: usize = 13;
/// DTLS handshake header size in bytes (RFC 6347 §4.2.2).
pub const DTLS_HANDSHAKE_HEADER_LEN: usize = 12;

/// RFC 6347 DTLS record content type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DtlsContentType {
    /// ChangeCipherSpec (20).
    ChangeCipherSpec,
    /// Alert (21).
    Alert,
    /// Handshake (22).
    Handshake,
    /// ApplicationData (23).
    ApplicationData,
    /// Unknown content type.
    Unknown(u8),
}

impl DtlsContentType {
    /// Convert wire byte to `DtlsContentType`.
    #[must_use]
    pub fn from_u8(v: u8) -> Self {
        match v {
            20 => Self::ChangeCipherSpec,
            21 => Self::Alert,
            22 => Self::Handshake,
            23 => Self::ApplicationData,
            other => Self::Unknown(other),
        }
    }

    /// Convert to wire byte.
    #[must_use]
    pub fn as_u8(self) -> u8 {
        match self {
            Self::ChangeCipherSpec => 20,
            Self::Alert => 21,
            Self::Handshake => 22,
            Self::ApplicationData => 23,
            Self::Unknown(v) => v,
        }
    }
}

/// RFC 6347 DTLS 1.2 record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DtlsRecord {
    /// Record content type.
    pub content_type: DtlsContentType,
    /// Protocol version (`0xFEFD` for DTLS 1.2).
    pub version: u16,
    /// 16-bit cipher epoch counter.
    pub epoch: u16,
    /// 48-bit per-epoch sequence number.
    pub sequence_number: u64,
    /// Record fragment payload.
    pub payload: Vec<u8>,
}

impl DtlsRecord {
    /// Quick RFC 7983 check whether `buf` begins with a DTLS record byte (`20..=63`).
    #[must_use]
    pub fn is_dtls_packet(buf: &[u8]) -> bool {
        buf.len() >= DTLS_RECORD_HEADER_LEN && (20..=63).contains(&buf[0])
    }

    /// Create a new DTLS 1.2 record.
    #[must_use]
    pub fn new(
        content_type: DtlsContentType,
        epoch: u16,
        sequence_number: u64,
        payload: Vec<u8>,
    ) -> Self {
        Self {
            content_type,
            version: DTLS_VERSION_1_2,
            epoch,
            sequence_number: sequence_number & 0x0000_FFFF_FFFF_FFFF,
            payload,
        }
    }

    /// Encode this DTLS record to wire bytes.
    pub fn encode(&self) -> Result<Vec<u8>, WebRtcError> {
        let len_u16 = u16::try_from(self.payload.len()).map_err(|_| {
            WebRtcError::DtlsError("DTLS record payload exceeds 65535 bytes".into())
        })?;
        let mut out = Vec::with_capacity(DTLS_RECORD_HEADER_LEN + self.payload.len());
        out.push(self.content_type.as_u8());
        out.extend_from_slice(&self.version.to_be_bytes());
        out.extend_from_slice(&self.epoch.to_be_bytes());
        let seq_bytes = self.sequence_number.to_be_bytes();
        out.extend_from_slice(&seq_bytes[2..8]); // 48-bit big-endian
        out.extend_from_slice(&len_u16.to_be_bytes());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    /// Decode a single DTLS record from `buf`, returning `(record, bytes_consumed)`.
    pub fn decode(buf: &[u8]) -> Result<(Self, usize), WebRtcError> {
        if buf.len() < DTLS_RECORD_HEADER_LEN {
            return Err(WebRtcError::BufferTooShort {
                expected: DTLS_RECORD_HEADER_LEN,
                actual: buf.len(),
            });
        }
        let content_type = DtlsContentType::from_u8(buf[0]);
        let version = u16::from_be_bytes([buf[1], buf[2]]);
        if version != DTLS_VERSION_1_2 && version != DTLS_VERSION_1_0 {
            return Err(WebRtcError::DtlsError(format!(
                "unsupported DTLS version 0x{version:04x}"
            )));
        }
        let epoch = u16::from_be_bytes([buf[3], buf[4]]);
        let seq = u64::from_be_bytes([0, 0, buf[5], buf[6], buf[7], buf[8], buf[9], buf[10]]);
        let frag_len = u16::from_be_bytes([buf[11], buf[12]]) as usize;
        let total = DTLS_RECORD_HEADER_LEN + frag_len;
        if buf.len() < total {
            return Err(WebRtcError::BufferTooShort {
                expected: total,
                actual: buf.len(),
            });
        }
        Ok((
            Self {
                content_type,
                version,
                epoch,
                sequence_number: seq,
                payload: buf[DTLS_RECORD_HEADER_LEN..total].to_vec(),
            },
            total,
        ))
    }
}

/// DTLS handshake message type (RFC 6347 §4.2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DtlsHandshakeType {
    ClientHello,
    ServerHello,
    HelloVerifyRequest,
    Certificate,
    ServerHelloDone,
    ClientKeyExchange,
    Finished,
    Unknown(u8),
}

impl DtlsHandshakeType {
    /// Convert wire byte to `DtlsHandshakeType`.
    #[must_use]
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::ClientHello,
            2 => Self::ServerHello,
            3 => Self::HelloVerifyRequest,
            11 => Self::Certificate,
            14 => Self::ServerHelloDone,
            16 => Self::ClientKeyExchange,
            20 => Self::Finished,
            other => Self::Unknown(other),
        }
    }

    /// Convert to wire byte.
    #[must_use]
    pub fn as_u8(self) -> u8 {
        match self {
            Self::ClientHello => 1,
            Self::ServerHello => 2,
            Self::HelloVerifyRequest => 3,
            Self::Certificate => 11,
            Self::ServerHelloDone => 14,
            Self::ClientKeyExchange => 16,
            Self::Finished => 20,
            Self::Unknown(v) => v,
        }
    }
}

/// DTLS handshake state machine state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DtlsHandshakeState {
    /// Handshake has not started.
    Initial,
    /// Client sent initial ClientHello (without cookie).
    ClientHelloSent,
    /// Client received HelloVerifyRequest and resent ClientHello with cookie.
    HelloVerifyReceived,
    /// ServerHello / Certificate flight exchanged.
    ServerHelloReceived,
    /// Peer certificate fingerprint verified against SDP.
    CertificateVerified,
    /// ChangeCipherSpec & Finished sent; awaiting peer Finished.
    ChangeCipherSpecSent,
    /// Handshake complete; SRTP keying material and application data ready.
    Established,
    /// Handshake failed (e.g. fingerprint mismatch or protocol error).
    Failed,
}

/// DTLS endpoint role (negotiated from SDP `a=setup`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DtlsRole {
    /// Active role: initiates ClientHello.
    Client,
    /// Passive role: responds with HelloVerifyRequest & ServerHello.
    Server,
}

/// RFC 5764 SRTP protection profile identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SrtpProtectionProfile {
    /// `SRTP_AES128_CM_HMAC_SHA1_80` (0x0001): 16B key, 14B salt, 10B auth tag.
    Aes128CmHmacSha1_80,
    /// `SRTP_AES128_CM_HMAC_SHA1_32` (0x0002): 16B key, 14B salt, 4B RTP auth tag (10B RTCP).
    Aes128CmHmacSha1_32,
}

impl SrtpProtectionProfile {
    /// Wire 16-bit profile ID (RFC 5764 §4.1.2).
    #[must_use]
    pub fn id(self) -> u16 {
        match self {
            Self::Aes128CmHmacSha1_80 => 0x0001,
            Self::Aes128CmHmacSha1_32 => 0x0002,
        }
    }

    /// SRTP authentication tag length in bytes.
    #[must_use]
    pub fn rtp_auth_tag_len(self) -> usize {
        match self {
            Self::Aes128CmHmacSha1_80 => 10,
            Self::Aes128CmHmacSha1_32 => 4,
        }
    }

    /// SRTCP authentication tag length in bytes (always 10 per RFC 5764).
    #[must_use]
    pub fn rtcp_auth_tag_len(self) -> usize {
        10
    }
}

/// Exported RFC 5764 SRTP keying material (client + server master keys & salts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedSrtpKeys {
    /// Negotiated SRTP protection profile.
    pub profile: SrtpProtectionProfile,
    /// Client write SRTP master key (16 bytes).
    pub client_master_key: [u8; 16],
    /// Server write SRTP master key (16 bytes).
    pub server_master_key: [u8; 16],
    /// Client write SRTP master salt (14 bytes).
    pub client_master_salt: [u8; 14],
    /// Server write SRTP master salt (14 bytes).
    pub server_master_salt: [u8; 14],
}

/// RFC 6347 DTLS 1.2 transport state machine with epoch/sequence tracking,
/// anti-replay, certificate SHA-256 fingerprint verification, and RFC 5764
/// SRTP key exporter.
#[derive(Debug, Clone)]
pub struct DtlsTransport {
    role: DtlsRole,
    state: DtlsHandshakeState,
    local_cert_der: Vec<u8>,
    local_fingerprint: DtlsFingerprint,
    expected_remote_fingerprint: Option<DtlsFingerprint>,
    remote_fingerprint: Option<DtlsFingerprint>,
    write_epoch: u16,
    write_seq: u64,
    read_epoch: u16,
    read_replay: ReplayWindow64,
    handshake_send_seq: u16,
    client_random: [u8; 32],
    server_random: [u8; 32],
    cookie: Vec<u8>,
    master_secret: Option<[u8; 48]>,
    profile: SrtpProtectionProfile,
    rng: DeterministicRng,
    transcript: Vec<u8>,
}

impl DtlsTransport {
    /// Create a new `DtlsTransport` with a local DER certificate blob.
    #[must_use]
    pub fn new(
        role: DtlsRole,
        local_cert_der: Vec<u8>,
        expected_remote_fingerprint: Option<DtlsFingerprint>,
        seed: u64,
    ) -> Self {
        let local_fingerprint = DtlsFingerprint::from_certificate_der(&local_cert_der);
        let mut rng = DeterministicRng::new(seed);
        let mut client_random = [0u8; 32];
        let mut server_random = [0u8; 32];
        match role {
            DtlsRole::Client => rng.fill_bytes(&mut client_random),
            DtlsRole::Server => rng.fill_bytes(&mut server_random),
        }
        Self {
            role,
            state: DtlsHandshakeState::Initial,
            local_cert_der,
            local_fingerprint,
            expected_remote_fingerprint,
            remote_fingerprint: None,
            write_epoch: 0,
            write_seq: 0,
            read_epoch: 0,
            read_replay: ReplayWindow64::new(),
            handshake_send_seq: 0,
            client_random,
            server_random,
            cookie: Vec::new(),
            master_secret: None,
            profile: SrtpProtectionProfile::Aes128CmHmacSha1_80,
            rng,
            transcript: Vec::new(),
        }
    }

    /// Current DTLS handshake state.
    #[must_use]
    pub fn state(&self) -> DtlsHandshakeState {
        self.state
    }

    /// Local DTLS role.
    #[must_use]
    pub fn role(&self) -> DtlsRole {
        self.role
    }

    /// Local certificate SHA-256 fingerprint.
    #[must_use]
    pub fn local_fingerprint(&self) -> &DtlsFingerprint {
        &self.local_fingerprint
    }

    /// Verified remote certificate fingerprint once received.
    #[must_use]
    pub fn remote_fingerprint(&self) -> Option<&DtlsFingerprint> {
        self.remote_fingerprint.as_ref()
    }

    /// Current write epoch.
    #[must_use]
    pub fn write_epoch(&self) -> u16 {
        self.write_epoch
    }

    /// Current read epoch.
    #[must_use]
    pub fn read_epoch(&self) -> u16 {
        self.read_epoch
    }

    /// Update the expected remote SDP fingerprint before handshake verification.
    pub fn set_expected_remote_fingerprint(&mut self, fp: DtlsFingerprint) {
        self.expected_remote_fingerprint = Some(fp);
    }

    /// Initiate the DTLS handshake (Client sends ClientHello).
    pub fn start_handshake(&mut self) -> Result<Vec<Vec<u8>>, WebRtcError> {
        if self.role != DtlsRole::Client {
            return Ok(Vec::new());
        }
        if self.state != DtlsHandshakeState::Initial {
            return Err(WebRtcError::DtlsError(
                "DTLS handshake already started".into(),
            ));
        }
        let ch = self.build_client_hello(&[])?;
        self.state = DtlsHandshakeState::ClientHelloSent;
        Ok(vec![ch])
    }

    /// Wrap an application data payload (e.g. SCTP packet) in a DTLS record.
    pub fn wrap_application_data(&mut self, payload: &[u8]) -> Result<Vec<u8>, WebRtcError> {
        if self.state != DtlsHandshakeState::Established {
            return Err(WebRtcError::DtlsError(
                "DTLS not established for application data".into(),
            ));
        }
        let seq = self.next_write_seq();
        let rec = DtlsRecord::new(
            DtlsContentType::ApplicationData,
            self.write_epoch,
            seq,
            payload.to_vec(),
        );
        rec.encode()
    }

    /// Process an incoming DTLS datagram (which may contain one or more records).
    /// Returns `(outbound_dtls_datagrams, received_application_data_payloads)`.
    #[allow(clippy::type_complexity)]
    pub fn handle_incoming(
        &mut self,
        datagram: &[u8],
    ) -> Result<(Vec<Vec<u8>>, Vec<Vec<u8>>), WebRtcError> {
        if self.state == DtlsHandshakeState::Failed {
            return Err(WebRtcError::DtlsError("DTLS transport is in Failed state".into()));
        }
        let mut outbound = Vec::new();
        let mut app_data = Vec::new();
        let mut offset = 0;

        while offset < datagram.len() {
            let (rec, consumed) = DtlsRecord::decode(&datagram[offset..])?;
            offset += consumed;

            // Validate epoch and per-epoch anti-replay window.
            if rec.epoch < self.read_epoch {
                continue;
            }
            if rec.epoch == self.read_epoch {
                self.read_replay.check_and_accept(rec.sequence_number)?;
            } else {
                // Advancing epoch (after ChangeCipherSpec).
                self.read_epoch = rec.epoch;
                self.read_replay = ReplayWindow64::new();
                self.read_replay.check_and_accept(rec.sequence_number)?;
            }

            match rec.content_type {
                DtlsContentType::Handshake => {
                    let replies = self.process_handshake_record(&rec.payload)?;
                    outbound.extend(replies);
                }
                DtlsContentType::ChangeCipherSpec => {
                    if rec.payload != [0x01] {
                        self.state = DtlsHandshakeState::Failed;
                        return Err(WebRtcError::DtlsError(
                            "invalid ChangeCipherSpec payload".into(),
                        ));
                    }
                    // Peer's next records will be on epoch + 1.
                }
                DtlsContentType::ApplicationData => {
                    if self.state != DtlsHandshakeState::Established {
                        return Err(WebRtcError::DtlsError(
                            "received ApplicationData before DTLS Established".into(),
                        ));
                    }
                    app_data.push(rec.payload);
                }
                DtlsContentType::Alert => {
                    if rec.payload.len() >= 2 && rec.payload[0] == 2 {
                        self.state = DtlsHandshakeState::Failed;
                        return Err(WebRtcError::DtlsError(format!(
                            "fatal DTLS alert received: code {}",
                            rec.payload[1]
                        )));
                    }
                }
                DtlsContentType::Unknown(t) => {
                    return Err(WebRtcError::DtlsError(format!(
                        "unknown DTLS content type {t}"
                    )));
                }
            }
        }
        Ok((outbound, app_data))
    }

    /// Export RFC 5764 / RFC 5705 `EXTRACTOR-dtls_srtp` keying material once
    /// the DTLS handshake is `Established`.
    pub fn export_srtp_keys(&self) -> Result<ExportedSrtpKeys, WebRtcError> {
        let master = self.master_secret.ok_or_else(|| {
            WebRtcError::DtlsError("DTLS master secret not yet derived".into())
        })?;
        let mut seed = Vec::with_capacity(64);
        seed.extend_from_slice(&self.client_random);
        seed.extend_from_slice(&self.server_random);
        // 2 * (16B key + 14B salt) = 60 bytes
        let material = tls12_prf_sha256(&master, b"EXTRACTOR-dtls_srtp", &seed, 60);
        let mut client_master_key = [0u8; 16];
        let mut server_master_key = [0u8; 16];
        let mut client_master_salt = [0u8; 14];
        let mut server_master_salt = [0u8; 14];
        client_master_key.copy_from_slice(&material[0..16]);
        server_master_key.copy_from_slice(&material[16..32]);
        client_master_salt.copy_from_slice(&material[32..46]);
        server_master_salt.copy_from_slice(&material[46..60]);
        Ok(ExportedSrtpKeys {
            profile: self.profile,
            client_master_key,
            server_master_key,
            client_master_salt,
            server_master_salt,
        })
    }

    fn next_write_seq(&mut self) -> u64 {
        let s = self.write_seq;
        self.write_seq = (self.write_seq + 1) & 0x0000_FFFF_FFFF_FFFF;
        s
    }

    fn wrap_handshake_msg(
        &mut self,
        msg_type: DtlsHandshakeType,
        body: &[u8],
        record_in_transcript: bool,
    ) -> Result<Vec<u8>, WebRtcError> {
        let seq = self.handshake_send_seq;
        self.handshake_send_seq = self.handshake_send_seq.wrapping_add(1);
        let len = body.len() as u32;
        let mut hs = Vec::with_capacity(DTLS_HANDSHAKE_HEADER_LEN + body.len());
        hs.push(msg_type.as_u8());
        hs.extend_from_slice(&len.to_be_bytes()[1..4]); // 24-bit length
        hs.extend_from_slice(&seq.to_be_bytes());
        hs.extend_from_slice(&[0, 0, 0]); // fragment_offset = 0
        hs.extend_from_slice(&len.to_be_bytes()[1..4]); // fragment_length = len
        hs.extend_from_slice(body);
        if record_in_transcript {
            self.transcript.extend_from_slice(&hs);
        }
        let rec_seq = self.next_write_seq();
        DtlsRecord::new(DtlsContentType::Handshake, self.write_epoch, rec_seq, hs).encode()
    }

    fn build_client_hello(&mut self, cookie: &[u8]) -> Result<Vec<u8>, WebRtcError> {
        let mut body = Vec::new();
        body.extend_from_slice(&DTLS_VERSION_1_2.to_be_bytes());
        body.extend_from_slice(&self.client_random);
        body.push(0); // session_id len
        body.push(cookie.len() as u8);
        body.extend_from_slice(cookie);
        // Cipher suite: TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256 (0xC02B)
        body.extend_from_slice(&2u16.to_be_bytes());
        body.extend_from_slice(&0xC02Bu16.to_be_bytes());
        // Compression methods: null
        body.push(1);
        body.push(0);
        // use_srtp extension (0x000E)
        let ext_data = [
            0x00, 0x04, // profiles len = 4
            0x00, 0x01, // SRTP_AES128_CM_HMAC_SHA1_80
            0x00, 0x02, // SRTP_AES128_CM_HMAC_SHA1_32
            0x00, // MKI len = 0
        ];
        let total_ext_len = (4 + ext_data.len()) as u16;
        body.extend_from_slice(&total_ext_len.to_be_bytes());
        body.extend_from_slice(&0x000Eu16.to_be_bytes());
        body.extend_from_slice(&(ext_data.len() as u16).to_be_bytes());
        body.extend_from_slice(&ext_data);
        self.wrap_handshake_msg(DtlsHandshakeType::ClientHello, &body, !cookie.is_empty())
    }

    fn build_hello_verify_request(&mut self) -> Result<Vec<u8>, WebRtcError> {
        let mut cookie = [0u8; 16];
        self.rng.fill_bytes(&mut cookie);
        self.cookie = cookie.to_vec();
        let mut body = Vec::with_capacity(2 + 1 + 16);
        body.extend_from_slice(&DTLS_VERSION_1_2.to_be_bytes());
        body.push(cookie.len() as u8);
        body.extend_from_slice(&cookie);
        self.wrap_handshake_msg(DtlsHandshakeType::HelloVerifyRequest, &body, false)
    }

    fn build_server_hello(&mut self) -> Result<Vec<u8>, WebRtcError> {
        let mut body = Vec::new();
        body.extend_from_slice(&DTLS_VERSION_1_2.to_be_bytes());
        body.extend_from_slice(&self.server_random);
        body.push(0); // session_id len
        body.extend_from_slice(&0xC02Bu16.to_be_bytes());
        body.push(0); // null compression
        // use_srtp extension selecting Aes128CmHmacSha1_80
        let ext_data = [0x00, 0x02, 0x00, 0x01, 0x00];
        let total_ext_len = (4 + ext_data.len()) as u16;
        body.extend_from_slice(&total_ext_len.to_be_bytes());
        body.extend_from_slice(&0x000Eu16.to_be_bytes());
        body.extend_from_slice(&(ext_data.len() as u16).to_be_bytes());
        body.extend_from_slice(&ext_data);
        self.wrap_handshake_msg(DtlsHandshakeType::ServerHello, &body, true)
    }

    fn build_certificate(&mut self) -> Result<Vec<u8>, WebRtcError> {
        let cert = self.local_cert_der.clone();
        let cert_len = cert.len() as u32;
        let list_len = cert_len + 3;
        let mut body = Vec::with_capacity(6 + cert.len());
        body.extend_from_slice(&list_len.to_be_bytes()[1..4]);
        body.extend_from_slice(&cert_len.to_be_bytes()[1..4]);
        body.extend_from_slice(&cert);
        self.wrap_handshake_msg(DtlsHandshakeType::Certificate, &body, true)
    }

    fn build_change_cipher_spec(&mut self) -> Result<Vec<u8>, WebRtcError> {
        let seq = self.next_write_seq();
        let bytes = DtlsRecord::new(
            DtlsContentType::ChangeCipherSpec,
            self.write_epoch,
            seq,
            vec![0x01],
        )
        .encode()?;
        self.write_epoch = self.write_epoch.wrapping_add(1);
        self.write_seq = 0;
        Ok(bytes)
    }

    fn derive_master_secret(&mut self, premaster: &[u8]) {
        let mut seed = Vec::with_capacity(64);
        seed.extend_from_slice(&self.client_random);
        seed.extend_from_slice(&self.server_random);
        let ms = tls12_prf_sha256(premaster, b"master secret", &seed, 48);
        let mut arr = [0u8; 48];
        arr.copy_from_slice(&ms);
        self.master_secret = Some(arr);
    }

    fn compute_verify_data(&self, label: &[u8]) -> Result<[u8; 12], WebRtcError> {
        let master = self.master_secret.ok_or_else(|| {
            WebRtcError::DtlsError("cannot compute Finished without master secret".into())
        })?;
        let hash = webrtc_sha256(&self.transcript);
        let vd = tls12_prf_sha256(&master, label, &hash, 12);
        let mut out = [0u8; 12];
        out.copy_from_slice(&vd);
        Ok(out)
    }

    fn process_handshake_record(&mut self, payload: &[u8]) -> Result<Vec<Vec<u8>>, WebRtcError> {
        if payload.len() < DTLS_HANDSHAKE_HEADER_LEN {
            return Err(WebRtcError::BufferTooShort {
                expected: DTLS_HANDSHAKE_HEADER_LEN,
                actual: payload.len(),
            });
        }
        let msg_type = DtlsHandshakeType::from_u8(payload[0]);
        let frag_len = u32::from_be_bytes([0, payload[9], payload[10], payload[11]]) as usize;
        if DTLS_HANDSHAKE_HEADER_LEN + frag_len > payload.len() {
            return Err(WebRtcError::DtlsError(
                "truncated DTLS handshake fragment".into(),
            ));
        }
        let body = &payload[DTLS_HANDSHAKE_HEADER_LEN..DTLS_HANDSHAKE_HEADER_LEN + frag_len];

        match (self.role, msg_type) {
            (DtlsRole::Server, DtlsHandshakeType::ClientHello) => {
                if body.len() < 36 {
                    return Err(WebRtcError::DtlsError("truncated ClientHello".into()));
                }
                self.client_random.copy_from_slice(&body[2..34]);
                let sid_len = body[34] as usize;
                let cookie_idx = 35 + sid_len;
                if cookie_idx >= body.len() {
                    return Err(WebRtcError::DtlsError(
                        "ClientHello missing cookie length".into(),
                    ));
                }
                let cookie_len = body[cookie_idx] as usize;
                let cookie_slice = body
                    .get(cookie_idx + 1..cookie_idx + 1 + cookie_len)
                    .ok_or_else(|| WebRtcError::DtlsError("truncated ClientHello cookie".into()))?;

                if cookie_len == 0 || self.cookie.is_empty() || !ct_eq(cookie_slice, &self.cookie) {
                    let hvr = self.build_hello_verify_request()?;
                    return Ok(vec![hvr]);
                }
                // Cookie verified: record ClientHello in transcript and send server flight.
                self.transcript.extend_from_slice(payload);
                let sh = self.build_server_hello()?;
                let cert = self.build_certificate()?;
                let shd = self.wrap_handshake_msg(DtlsHandshakeType::ServerHelloDone, &[], true)?;
                self.state = DtlsHandshakeState::ServerHelloReceived;
                Ok(vec![sh, cert, shd])
            }
            (DtlsRole::Client, DtlsHandshakeType::HelloVerifyRequest) => {
                if body.len() < 3 {
                    return Err(WebRtcError::DtlsError("truncated HelloVerifyRequest".into()));
                }
                let cookie_len = body[2] as usize;
                let cookie = body
                    .get(3..3 + cookie_len)
                    .ok_or_else(|| WebRtcError::DtlsError("truncated HVR cookie".into()))?
                    .to_vec();
                self.cookie = cookie.clone();
                let ch2 = self.build_client_hello(&cookie)?;
                self.state = DtlsHandshakeState::HelloVerifyReceived;
                Ok(vec![ch2])
            }
            (DtlsRole::Client, DtlsHandshakeType::ServerHello) => {
                if body.len() < 34 {
                    return Err(WebRtcError::DtlsError("truncated ServerHello".into()));
                }
                self.transcript.extend_from_slice(payload);
                self.server_random.copy_from_slice(&body[2..34]);
                self.state = DtlsHandshakeState::ServerHelloReceived;
                Ok(Vec::new())
            }
            (_, DtlsHandshakeType::Certificate) => {
                self.transcript.extend_from_slice(payload);
                if body.len() < 6 {
                    return Err(WebRtcError::DtlsError("truncated Certificate message".into()));
                }
                let cert_len = u32::from_be_bytes([0, body[3], body[4], body[5]]) as usize;
                let cert_der = body
                    .get(6..6 + cert_len)
                    .ok_or_else(|| WebRtcError::DtlsError("truncated DER certificate".into()))?;
                let peer_fp = DtlsFingerprint::from_certificate_der(cert_der);
                if let Some(ref expected) = self.expected_remote_fingerprint
                    && !peer_fp.matches(expected)
                {
                    self.state = DtlsHandshakeState::Failed;
                    return Err(WebRtcError::DtlsError(
                        "peer DTLS certificate fingerprint mismatch against SDP".into(),
                    ));
                }
                self.remote_fingerprint = Some(peer_fp);
                self.state = DtlsHandshakeState::CertificateVerified;
                Ok(Vec::new())
            }
            (DtlsRole::Client, DtlsHandshakeType::ServerHelloDone) => {
                self.transcript.extend_from_slice(payload);
                let mut premaster = [0u8; 32];
                self.rng.fill_bytes(&mut premaster);
                self.derive_master_secret(&premaster);

                let cert = self.build_certificate()?;
                let cke = self.wrap_handshake_msg(
                    DtlsHandshakeType::ClientKeyExchange,
                    &premaster,
                    true,
                )?;
                let ccs = self.build_change_cipher_spec()?;
                let vd = self.compute_verify_data(b"client finished")?;
                let fin = self.wrap_handshake_msg(DtlsHandshakeType::Finished, &vd, true)?;
                self.state = DtlsHandshakeState::ChangeCipherSpecSent;
                Ok(vec![cert, cke, ccs, fin])
            }
            (DtlsRole::Server, DtlsHandshakeType::ClientKeyExchange) => {
                self.transcript.extend_from_slice(payload);
                self.derive_master_secret(body);
                Ok(Vec::new())
            }
            (DtlsRole::Server, DtlsHandshakeType::Finished) => {
                let expected = self.compute_verify_data(b"client finished")?;
                if body.len() != 12 || !ct_eq(body, &expected) {
                    self.state = DtlsHandshakeState::Failed;
                    return Err(WebRtcError::DtlsError(
                        "client Finished verify_data mismatch".into(),
                    ));
                }
                self.transcript.extend_from_slice(payload);
                let ccs = self.build_change_cipher_spec()?;
                let vd = self.compute_verify_data(b"server finished")?;
                let fin = self.wrap_handshake_msg(DtlsHandshakeType::Finished, &vd, true)?;
                self.state = DtlsHandshakeState::Established;
                Ok(vec![ccs, fin])
            }
            (DtlsRole::Client, DtlsHandshakeType::Finished) => {
                let expected = self.compute_verify_data(b"server finished")?;
                if body.len() != 12 || !ct_eq(body, &expected) {
                    self.state = DtlsHandshakeState::Failed;
                    return Err(WebRtcError::DtlsError(
                        "server Finished verify_data mismatch".into(),
                    ));
                }
                self.transcript.extend_from_slice(payload);
                self.state = DtlsHandshakeState::Established;
                Ok(Vec::new())
            }
            _ => Err(WebRtcError::DtlsError(format!(
                "unexpected DTLS handshake message {:?} for role {:?}",
                msg_type, self.role
            ))),
        }
    }
}

// ============================================================================
// RTP & RTCP Packet Codecs (RFC 3550, RFC 4585, RFC 5104)
// ============================================================================

/// RFC 3550 RTP packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtpPacket {
    /// RTP version (always 2).
    pub version: u8,
    /// Padding flag.
    pub padding: bool,
    /// Header extension flag.
    pub extension: bool,
    /// Marker bit.
    pub marker: bool,
    /// 7-bit payload type.
    pub payload_type: u8,
    /// 16-bit sequence number.
    pub sequence_number: u16,
    /// 32-bit RTP timestamp.
    pub timestamp: u32,
    /// 32-bit Synchronization Source identifier.
    pub ssrc: u32,
    /// Contributing Source identifiers (up to 15).
    pub csrcs: Vec<u32>,
    /// Optional 16-bit header extension profile (e.g. `0xBEDE` for RFC 8285).
    pub extension_profile: u16,
    /// Raw header extension payload (multiple of 4 bytes).
    pub extension_data: Vec<u8>,
    /// Media payload bytes.
    pub payload: Vec<u8>,
    /// Trailing padding length (0 if `padding == false`).
    pub padding_len: u8,
}

impl RtpPacket {
    /// Construct a standard RTP v2 packet.
    #[must_use]
    pub fn new(
        payload_type: u8,
        sequence_number: u16,
        timestamp: u32,
        ssrc: u32,
        payload: Vec<u8>,
    ) -> Self {
        Self {
            version: 2,
            padding: false,
            extension: false,
            marker: false,
            payload_type: payload_type & 0x7F,
            sequence_number,
            timestamp,
            ssrc,
            csrcs: Vec::new(),
            extension_profile: 0,
            extension_data: Vec::new(),
            payload,
            padding_len: 0,
        }
    }

    /// Quick RFC 7983 check whether `buf` is RTP or RTCP (first byte `128..=191`).
    #[must_use]
    pub fn is_rtp_or_rtcp(buf: &[u8]) -> bool {
        buf.len() >= 2 && (128..=191).contains(&buf[0])
    }

    /// Quick RFC 5761 check whether an RTP/RTCP packet is RTCP (PT 192..=223).
    #[must_use]
    pub fn is_rtcp(buf: &[u8]) -> bool {
        Self::is_rtp_or_rtcp(buf) && (192..=223).contains(&buf[1])
    }

    /// Compute the RTP header length (in bytes) of a raw wire buffer without
    /// copying the payload.
    pub fn parse_header_len(buf: &[u8]) -> Result<usize, WebRtcError> {
        if buf.len() < 12 {
            return Err(WebRtcError::BufferTooShort {
                expected: 12,
                actual: buf.len(),
            });
        }
        let version = buf[0] >> 6;
        if version != 2 {
            return Err(WebRtcError::RtpError(format!(
                "unsupported RTP version {version}"
            )));
        }
        let cc = (buf[0] & 0x0F) as usize;
        let has_ext = (buf[0] & 0x10) != 0;
        let mut offset = 12 + cc * 4;
        if offset > buf.len() {
            return Err(WebRtcError::BufferTooShort {
                expected: offset,
                actual: buf.len(),
            });
        }
        if has_ext {
            if offset + 4 > buf.len() {
                return Err(WebRtcError::BufferTooShort {
                    expected: offset + 4,
                    actual: buf.len(),
                });
            }
            let ext_words = u16::from_be_bytes([buf[offset + 2], buf[offset + 3]]) as usize;
            offset += 4 + ext_words * 4;
            if offset > buf.len() {
                return Err(WebRtcError::BufferTooShort {
                    expected: offset,
                    actual: buf.len(),
                });
            }
        }
        Ok(offset)
    }

    /// Encode this RTP packet to wire bytes.
    pub fn encode(&self) -> Result<Vec<u8>, WebRtcError> {
        if self.csrcs.len() > 15 {
            return Err(WebRtcError::RtpError("RTP CSRC count exceeds 15".into()));
        }
        if self.extension && !self.extension_data.len().is_multiple_of(4) {
            return Err(WebRtcError::RtpError(
                "RTP extension data length must be a multiple of 4".into(),
            ));
        }
        let pad_len = if self.padding {
            self.padding_len.max(1)
        } else {
            0
        };
        let mut out = Vec::with_capacity(
            12 + self.csrcs.len() * 4
                + if self.extension {
                    4 + self.extension_data.len()
                } else {
                    0
                }
                + self.payload.len()
                + usize::from(pad_len),
        );
        let b0 = ((self.version & 0x03) << 6)
            | (u8::from(self.padding) << 5)
            | (u8::from(self.extension) << 4)
            | (self.csrcs.len() as u8 & 0x0F);
        let b1 = (u8::from(self.marker) << 7) | (self.payload_type & 0x7F);
        out.push(b0);
        out.push(b1);
        out.extend_from_slice(&self.sequence_number.to_be_bytes());
        out.extend_from_slice(&self.timestamp.to_be_bytes());
        out.extend_from_slice(&self.ssrc.to_be_bytes());
        for &csrc in &self.csrcs {
            out.extend_from_slice(&csrc.to_be_bytes());
        }
        if self.extension {
            out.extend_from_slice(&self.extension_profile.to_be_bytes());
            let words = (self.extension_data.len() / 4) as u16;
            out.extend_from_slice(&words.to_be_bytes());
            out.extend_from_slice(&self.extension_data);
        }
        out.extend_from_slice(&self.payload);
        if pad_len > 0 {
            out.extend(std::iter::repeat_n(0, usize::from(pad_len - 1)));
            out.push(pad_len);
        }
        Ok(out)
    }

    /// Decode an RTP packet from wire bytes.
    pub fn decode(buf: &[u8]) -> Result<Self, WebRtcError> {
        let header_len = Self::parse_header_len(buf)?;
        let version = buf[0] >> 6;
        let padding = (buf[0] & 0x20) != 0;
        let extension = (buf[0] & 0x10) != 0;
        let cc = (buf[0] & 0x0F) as usize;
        let marker = (buf[1] & 0x80) != 0;
        let payload_type = buf[1] & 0x7F;
        let sequence_number = u16::from_be_bytes([buf[2], buf[3]]);
        let timestamp = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let ssrc = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]);

        let mut csrcs = Vec::with_capacity(cc);
        let mut offset = 12;
        for _ in 0..cc {
            csrcs.push(u32::from_be_bytes([
                buf[offset],
                buf[offset + 1],
                buf[offset + 2],
                buf[offset + 3],
            ]));
            offset += 4;
        }

        let mut extension_profile = 0u16;
        let mut extension_data = Vec::new();
        if extension {
            extension_profile = u16::from_be_bytes([buf[offset], buf[offset + 1]]);
            let ext_words = u16::from_be_bytes([buf[offset + 2], buf[offset + 3]]) as usize;
            extension_data = buf[offset + 4..offset + 4 + ext_words * 4].to_vec();
        }

        let (payload, padding_len) = if padding {
            if header_len >= buf.len() {
                return Err(WebRtcError::RtpError(
                    "RTP padding bit set on empty payload".into(),
                ));
            }
            let pad = *buf.last().expect("non-empty");
            if pad == 0 || usize::from(pad) > buf.len() - header_len {
                return Err(WebRtcError::RtpError(format!(
                    "invalid RTP padding length {pad}"
                )));
            }
            (buf[header_len..buf.len() - usize::from(pad)].to_vec(), pad)
        } else {
            (buf[header_len..].to_vec(), 0)
        };

        Ok(Self {
            version,
            padding,
            extension,
            marker,
            payload_type,
            sequence_number,
            timestamp,
            ssrc,
            csrcs,
            extension_profile,
            extension_data,
            payload,
            padding_len,
        })
    }
}

/// RTCP reception report block (RFC 3550 §6.4.1, 24 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtcpReportBlock {
    pub ssrc: u32,
    pub fraction_lost: u8,
    pub cumulative_lost: i32,
    pub highest_seq: u32,
    pub jitter: u32,
    pub last_sr: u32,
    pub delay_since_last_sr: u32,
}

impl RtcpReportBlock {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.ssrc.to_be_bytes());
        let lost24 = (self.cumulative_lost as u32) & 0x00FF_FFFF;
        let word = (u32::from(self.fraction_lost) << 24) | lost24;
        out.extend_from_slice(&word.to_be_bytes());
        out.extend_from_slice(&self.highest_seq.to_be_bytes());
        out.extend_from_slice(&self.jitter.to_be_bytes());
        out.extend_from_slice(&self.last_sr.to_be_bytes());
        out.extend_from_slice(&self.delay_since_last_sr.to_be_bytes());
    }

    fn decode(buf: &[u8]) -> Result<Self, WebRtcError> {
        if buf.len() < 24 {
            return Err(WebRtcError::BufferTooShort {
                expected: 24,
                actual: buf.len(),
            });
        }
        let ssrc = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let fraction_lost = buf[4];
        let raw_lost = u32::from_be_bytes([0, buf[5], buf[6], buf[7]]);
        // Sign-extend 24-bit two's complement integer.
        let cumulative_lost = if (raw_lost & 0x0080_0000) != 0 {
            (raw_lost | 0xFF00_0000) as i32
        } else {
            raw_lost as i32
        };
        let highest_seq = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]);
        let jitter = u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]);
        let last_sr = u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]);
        let delay_since_last_sr = u32::from_be_bytes([buf[20], buf[21], buf[22], buf[23]]);
        Ok(Self {
            ssrc,
            fraction_lost,
            cumulative_lost,
            highest_seq,
            jitter,
            last_sr,
            delay_since_last_sr,
        })
    }
}

/// RTCP Sender Report (PT 200).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtcpSenderReport {
    pub ssrc: u32,
    pub ntp_time: u64,
    pub rtp_time: u32,
    pub packet_count: u32,
    pub octet_count: u32,
    pub reports: Vec<RtcpReportBlock>,
}

/// RTCP Receiver Report (PT 201).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtcpReceiverReport {
    pub ssrc: u32,
    pub reports: Vec<RtcpReportBlock>,
}

/// RTCP Generic NACK (RFC 4585 §6.2.1, PT 205, FMT 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtcpNack {
    pub sender_ssrc: u32,
    pub media_ssrc: u32,
    /// `(packet_id, bitmask_of_following_16_lost_packets)`.
    pub nacks: Vec<(u16, u16)>,
}

impl RtcpNack {
    /// Expand `(pid, blp)` pairs into the full list of lost 16-bit RTP sequence numbers.
    #[must_use]
    pub fn lost_sequence_numbers(&self) -> Vec<u16> {
        let mut out = Vec::new();
        for &(pid, blp) in &self.nacks {
            out.push(pid);
            for bit in 0..16u16 {
                if (blp & (1u16 << bit)) != 0 {
                    out.push(pid.wrapping_add(bit + 1));
                }
            }
        }
        out
    }

    /// Compress a sorted/unsorted list of lost RTP sequence numbers into `(pid, blp)` pairs.
    #[must_use]
    pub fn from_lost_sequences(sender_ssrc: u32, media_ssrc: u32, lost: &[u16]) -> Self {
        if lost.is_empty() {
            return Self {
                sender_ssrc,
                media_ssrc,
                nacks: Vec::new(),
            };
        }
        let mut nacks: Vec<(u16, u16)> = Vec::new();
        let mut i = 0;
        while i < lost.len() {
            let pid = lost[i];
            let mut blp = 0u16;
            i += 1;
            while i < lost.len() {
                let diff = lost[i].wrapping_sub(pid);
                if (1..=16).contains(&diff) {
                    blp |= 1u16 << (diff - 1);
                    i += 1;
                } else {
                    break;
                }
            }
            nacks.push((pid, blp));
        }
        Self {
            sender_ssrc,
            media_ssrc,
            nacks,
        }
    }
}

/// RTCP Receiver Estimated Maximum Bitrate (`REMB`, PT 206, FMT 15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtcpRemb {
    pub sender_ssrc: u32,
    pub media_ssrc: u32,
    /// Estimated bitrate in bits per second.
    pub bitrate_bps: u64,
    /// Target SSRCs covered by this bitrate estimate.
    pub ssrcs: Vec<u32>,
}

/// RFC 3550 / RFC 4585 / RFC 5104 RTCP packet variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtcpPacket {
    /// Sender Report (PT 200).
    SenderReport(RtcpSenderReport),
    /// Receiver Report (PT 201).
    ReceiverReport(RtcpReceiverReport),
    /// Source Description CNAME chunks (PT 202).
    SourceDescription(Vec<(u32, String)>),
    /// Goodbye (PT 203).
    Goodbye { ssrcs: Vec<u32>, reason: Option<String> },
    /// Transport-layer NACK (PT 205, FMT 1).
    Nack(RtcpNack),
    /// Payload-specific Picture Loss Indication (PT 206, FMT 1).
    Pli { sender_ssrc: u32, media_ssrc: u32 },
    /// Payload-specific Full Intra Request (PT 206, FMT 4).
    Fir {
        sender_ssrc: u32,
        media_ssrc: u32,
        requests: Vec<(u32, u8)>,
    },
    /// Receiver Estimated Maximum Bitrate (PT 206, FMT 15).
    Remb(RtcpRemb),
    /// Unrecognized RTCP packet preserved verbatim.
    Unknown {
        pt: u8,
        rc_or_fmt: u8,
        payload: Vec<u8>,
    },
}

impl RtcpPacket {
    /// Encode a single RTCP packet to 32-bit-aligned wire bytes.
    pub fn encode(&self) -> Result<Vec<u8>, WebRtcError> {
        let (rc_or_fmt, pt, mut body) = match self {
            Self::SenderReport(sr) => {
                let mut b = Vec::with_capacity(24 + sr.reports.len() * 24);
                b.extend_from_slice(&sr.ssrc.to_be_bytes());
                b.extend_from_slice(&sr.ntp_time.to_be_bytes());
                b.extend_from_slice(&sr.rtp_time.to_be_bytes());
                b.extend_from_slice(&sr.packet_count.to_be_bytes());
                b.extend_from_slice(&sr.octet_count.to_be_bytes());
                for r in &sr.reports {
                    r.encode(&mut b);
                }
                ((sr.reports.len() as u8) & 0x1F, 200u8, b)
            }
            Self::ReceiverReport(rr) => {
                let mut b = Vec::with_capacity(4 + rr.reports.len() * 24);
                b.extend_from_slice(&rr.ssrc.to_be_bytes());
                for r in &rr.reports {
                    r.encode(&mut b);
                }
                ((rr.reports.len() as u8) & 0x1F, 201u8, b)
            }
            Self::SourceDescription(chunks) => {
                let mut b = Vec::new();
                for (ssrc, cname) in chunks {
                    b.extend_from_slice(&ssrc.to_be_bytes());
                    let bytes = cname.as_bytes();
                    let len = bytes.len().min(255);
                    b.push(1); // CNAME item type
                    b.push(len as u8);
                    b.extend_from_slice(&bytes[..len]);
                    b.push(0); // END item
                    while b.len() % 4 != 0 {
                        b.push(0);
                    }
                }
                ((chunks.len() as u8) & 0x1F, 202u8, b)
            }
            Self::Goodbye { ssrcs, reason } => {
                let mut b = Vec::new();
                for &s in ssrcs {
                    b.extend_from_slice(&s.to_be_bytes());
                }
                if let Some(r) = reason {
                    let rb = r.as_bytes();
                    let len = rb.len().min(255);
                    b.push(len as u8);
                    b.extend_from_slice(&rb[..len]);
                    while b.len() % 4 != 0 {
                        b.push(0);
                    }
                }
                ((ssrcs.len() as u8) & 0x1F, 203u8, b)
            }
            Self::Nack(nack) => {
                let mut b = Vec::with_capacity(8 + nack.nacks.len() * 4);
                b.extend_from_slice(&nack.sender_ssrc.to_be_bytes());
                b.extend_from_slice(&nack.media_ssrc.to_be_bytes());
                for &(pid, blp) in &nack.nacks {
                    b.extend_from_slice(&pid.to_be_bytes());
                    b.extend_from_slice(&blp.to_be_bytes());
                }
                (1u8, 205u8, b)
            }
            Self::Pli {
                sender_ssrc,
                media_ssrc,
            } => {
                let mut b = Vec::with_capacity(8);
                b.extend_from_slice(&sender_ssrc.to_be_bytes());
                b.extend_from_slice(&media_ssrc.to_be_bytes());
                (1u8, 206u8, b)
            }
            Self::Fir {
                sender_ssrc,
                media_ssrc,
                requests,
            } => {
                let mut b = Vec::with_capacity(8 + requests.len() * 8);
                b.extend_from_slice(&sender_ssrc.to_be_bytes());
                b.extend_from_slice(&media_ssrc.to_be_bytes());
                for &(ssrc, seq) in requests {
                    b.extend_from_slice(&ssrc.to_be_bytes());
                    b.push(seq);
                    b.extend_from_slice(&[0, 0, 0]);
                }
                (4u8, 206u8, b)
            }
            Self::Remb(remb) => {
                let mut b = Vec::with_capacity(16 + remb.ssrcs.len() * 4);
                b.extend_from_slice(&remb.sender_ssrc.to_be_bytes());
                b.extend_from_slice(&remb.media_ssrc.to_be_bytes());
                b.extend_from_slice(b"REMB");
                b.push(remb.ssrcs.len() as u8);
                // Encode bitrate as 6-bit exponent + 18-bit mantissa.
                let mut exp: u8 = 0;
                let mut mantissa = remb.bitrate_bps;
                while mantissa > 0x3_FFFF && exp < 63 {
                    mantissa >>= 1;
                    exp += 1;
                }
                let m = (mantissa as u32) & 0x3_FFFF;
                b.push((exp << 2) | ((m >> 16) as u8 & 0x03));
                b.push(((m >> 8) & 0xFF) as u8);
                b.push((m & 0xFF) as u8);
                for &s in &remb.ssrcs {
                    b.extend_from_slice(&s.to_be_bytes());
                }
                (15u8, 206u8, b)
            }
            Self::Unknown {
                pt,
                rc_or_fmt,
                payload,
            } => (*rc_or_fmt & 0x1F, *pt, payload.clone()),
        };

        while body.len() % 4 != 0 {
            body.push(0);
        }
        let words_minus_one = (body.len() / 4) as u16;
        let mut out = Vec::with_capacity(4 + body.len());
        out.push(0x80 | (rc_or_fmt & 0x1F));
        out.push(pt);
        out.extend_from_slice(&words_minus_one.to_be_bytes());
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Encode a compound RTCP packet containing multiple RTCP sub-packets.
    pub fn encode_compound(packets: &[Self]) -> Result<Vec<u8>, WebRtcError> {
        let mut out = Vec::new();
        for pkt in packets {
            out.extend_from_slice(&pkt.encode()?);
        }
        Ok(out)
    }

    /// Decode a compound RTCP datagram into its constituent RTCP packets.
    pub fn decode_compound(buf: &[u8]) -> Result<Vec<Self>, WebRtcError> {
        let mut packets = Vec::new();
        let mut offset = 0;
        while offset < buf.len() {
            if offset + 4 > buf.len() {
                return Err(WebRtcError::BufferTooShort {
                    expected: offset + 4,
                    actual: buf.len(),
                });
            }
            let version = buf[offset] >> 6;
            if version != 2 {
                return Err(WebRtcError::RtpError(format!(
                    "unsupported RTCP version {version}"
                )));
            }
            let padding = (buf[offset] & 0x20) != 0;
            let rc_or_fmt = buf[offset] & 0x1F;
            let pt = buf[offset + 1];
            let length_words = u16::from_be_bytes([buf[offset + 2], buf[offset + 3]]) as usize;
            let pkt_len = (length_words + 1) * 4;
            if offset + pkt_len > buf.len() {
                return Err(WebRtcError::BufferTooShort {
                    expected: offset + pkt_len,
                    actual: buf.len(),
                });
            }
            let mut body = &buf[offset + 4..offset + pkt_len];
            if padding {
                if body.is_empty() {
                    return Err(WebRtcError::RtpError("empty padded RTCP body".into()));
                }
                let pad = usize::from(*body.last().expect("non-empty"));
                if pad == 0 || pad > body.len() {
                    return Err(WebRtcError::RtpError("invalid RTCP padding length".into()));
                }
                body = &body[..body.len() - pad];
            }

            let parsed = match pt {
                200 => {
                    if body.len() < 24 {
                        return Err(WebRtcError::RtpError("truncated RTCP SR".into()));
                    }
                    let ssrc = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                    let ntp_time = u64::from_be_bytes([
                        body[4], body[5], body[6], body[7], body[8], body[9], body[10], body[11],
                    ]);
                    let rtp_time = u32::from_be_bytes([body[12], body[13], body[14], body[15]]);
                    let packet_count =
                        u32::from_be_bytes([body[16], body[17], body[18], body[19]]);
                    let octet_count = u32::from_be_bytes([body[20], body[21], body[22], body[23]]);
                    let mut reports = Vec::new();
                    let mut roff = 24;
                    for _ in 0..rc_or_fmt {
                        if roff + 24 > body.len() {
                            break;
                        }
                        reports.push(RtcpReportBlock::decode(&body[roff..roff + 24])?);
                        roff += 24;
                    }
                    Self::SenderReport(RtcpSenderReport {
                        ssrc,
                        ntp_time,
                        rtp_time,
                        packet_count,
                        octet_count,
                        reports,
                    })
                }
                201 => {
                    if body.len() < 4 {
                        return Err(WebRtcError::RtpError("truncated RTCP RR".into()));
                    }
                    let ssrc = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                    let mut reports = Vec::new();
                    let mut roff = 4;
                    for _ in 0..rc_or_fmt {
                        if roff + 24 > body.len() {
                            break;
                        }
                        reports.push(RtcpReportBlock::decode(&body[roff..roff + 24])?);
                        roff += 24;
                    }
                    Self::ReceiverReport(RtcpReceiverReport { ssrc, reports })
                }
                202 => {
                    let mut chunks = Vec::new();
                    let mut coff = 0;
                    for _ in 0..rc_or_fmt {
                        if coff + 4 > body.len() {
                            break;
                        }
                        let ssrc = u32::from_be_bytes([
                            body[coff],
                            body[coff + 1],
                            body[coff + 2],
                            body[coff + 3],
                        ]);
                        coff += 4;
                        let mut cname = String::new();
                        while coff < body.len() {
                            let item_type = body[coff];
                            coff += 1;
                            if item_type == 0 {
                                // Align to 4-byte boundary.
                                while coff % 4 != 0 && coff < body.len() {
                                    coff += 1;
                                }
                                break;
                            }
                            if coff >= body.len() {
                                break;
                            }
                            let item_len = usize::from(body[coff]);
                            coff += 1;
                            if coff + item_len > body.len() {
                                break;
                            }
                            if item_type == 1 {
                                cname = String::from_utf8_lossy(&body[coff..coff + item_len])
                                    .into_owned();
                            }
                            coff += item_len;
                        }
                        chunks.push((ssrc, cname));
                    }
                    Self::SourceDescription(chunks)
                }
                203 => {
                    let mut ssrcs = Vec::new();
                    let mut boff = 0;
                    for _ in 0..rc_or_fmt {
                        if boff + 4 > body.len() {
                            break;
                        }
                        ssrcs.push(u32::from_be_bytes([
                            body[boff],
                            body[boff + 1],
                            body[boff + 2],
                            body[boff + 3],
                        ]));
                        boff += 4;
                    }
                    let reason = if boff < body.len() {
                        let rlen = usize::from(body[boff]);
                        boff += 1;
                        if boff + rlen <= body.len() {
                            Some(String::from_utf8_lossy(&body[boff..boff + rlen]).into_owned())
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    Self::Goodbye { ssrcs, reason }
                }
                205 if rc_or_fmt == 1 => {
                    if body.len() < 8 {
                        return Err(WebRtcError::RtpError("truncated RTCP NACK".into()));
                    }
                    let sender_ssrc = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                    let media_ssrc = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
                    let mut nacks = Vec::new();
                    for fci in body[8..].as_chunks::<4>().0 {
                        let pid = u16::from_be_bytes([fci[0], fci[1]]);
                        let blp = u16::from_be_bytes([fci[2], fci[3]]);
                        nacks.push((pid, blp));
                    }
                    Self::Nack(RtcpNack {
                        sender_ssrc,
                        media_ssrc,
                        nacks,
                    })
                }
                206 if rc_or_fmt == 1 => {
                    if body.len() < 8 {
                        return Err(WebRtcError::RtpError("truncated RTCP PLI".into()));
                    }
                    let sender_ssrc = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                    let media_ssrc = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
                    Self::Pli {
                        sender_ssrc,
                        media_ssrc,
                    }
                }
                206 if rc_or_fmt == 4 => {
                    if body.len() < 8 {
                        return Err(WebRtcError::RtpError("truncated RTCP FIR".into()));
                    }
                    let sender_ssrc = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                    let media_ssrc = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
                    let mut requests = Vec::new();
                    for chunk in body[8..].as_chunks::<8>().0 {
                        let s = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                        let seq = chunk[4];
                        requests.push((s, seq));
                    }
                    Self::Fir {
                        sender_ssrc,
                        media_ssrc,
                        requests,
                    }
                }
                206 if rc_or_fmt == 15 && body.len() >= 16 && &body[8..12] == b"REMB" => {
                    let sender_ssrc = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                    let media_ssrc = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
                    let num_ssrc = usize::from(body[12]);
                    let exp = (body[13] >> 2) & 0x3F;
                    let mantissa = (u64::from(body[13] & 0x03) << 16)
                        | (u64::from(body[14]) << 8)
                        | u64::from(body[15]);
                    let bitrate_bps = mantissa.checked_shl(u32::from(exp)).unwrap_or(u64::MAX);
                    let mut ssrcs = Vec::with_capacity(num_ssrc);
                    let mut soff = 16;
                    for _ in 0..num_ssrc {
                        if soff + 4 > body.len() {
                            break;
                        }
                        ssrcs.push(u32::from_be_bytes([
                            body[soff],
                            body[soff + 1],
                            body[soff + 2],
                            body[soff + 3],
                        ]));
                        soff += 4;
                    }
                    Self::Remb(RtcpRemb {
                        sender_ssrc,
                        media_ssrc,
                        bitrate_bps,
                        ssrcs,
                    })
                }
                _ => Self::Unknown {
                    pt,
                    rc_or_fmt,
                    payload: body.to_vec(),
                },
            };

            packets.push(parsed);
            offset += pkt_len;
        }
        Ok(packets)
    }
}

// ============================================================================
// RFC 3711 Anti-Replay Window, Key Derivation & SRTP/SRTCP Session
// ============================================================================

/// 64-packet sliding-window anti-replay tracker (RFC 3711 §3.3.2 & RFC 6347).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayWindow64 {
    initialized: bool,
    highest: u64,
    mask: u64,
}

impl ReplayWindow64 {
    /// Create a fresh empty 64-packet anti-replay window.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Highest accepted packet index so far, if any.
    #[must_use]
    pub fn highest(&self) -> Option<u64> {
        self.initialized.then_some(self.highest)
    }

    /// Check whether `index` is acceptable (neither a duplicate nor older than
    /// `highest - 63`), without mutating the window.
    pub fn check(&self, index: u64) -> Result<(), WebRtcError> {
        if !self.initialized {
            return Ok(());
        }
        if index > self.highest {
            return Ok(());
        }
        let delta = self.highest - index;
        if delta >= 64 {
            return Err(WebRtcError::SrtpReplayRejected { index });
        }
        if (self.mask & (1u64 << delta)) != 0 {
            return Err(WebRtcError::SrtpReplayRejected { index });
        }
        Ok(())
    }

    /// Mark `index` as received (typically called after MAC verification).
    pub fn accept(&mut self, index: u64) {
        if !self.initialized {
            self.initialized = true;
            self.highest = index;
            self.mask = 1;
            return;
        }
        if index > self.highest {
            let shift = index - self.highest;
            if shift >= 64 {
                self.mask = 1;
            } else {
                self.mask = (self.mask << shift) | 1;
            }
            self.highest = index;
        } else {
            let delta = self.highest - index;
            if delta < 64 {
                self.mask |= 1u64 << delta;
            }
        }
    }

    /// Atomically check and accept `index`.
    pub fn check_and_accept(&mut self, index: u64) -> Result<(), WebRtcError> {
        self.check(index)?;
        self.accept(index);
        Ok(())
    }
}

/// RFC 3711 §4.3.1 SRTP & SRTCP session key derivation (AES-128-CM PRF).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtpKeyDerivation {
    /// Derived 16-byte SRTP session encryption key (label `0x00`).
    pub srtp_enc_key: [u8; 16],
    /// Derived 20-byte SRTP session authentication key (label `0x01`).
    pub srtp_auth_key: [u8; 20],
    /// Derived 14-byte SRTP session salt (label `0x02`).
    pub srtp_salt: [u8; 14],
    /// Derived 16-byte SRTCP session encryption key (label `0x03`).
    pub srtcp_enc_key: [u8; 16],
    /// Derived 20-byte SRTCP session authentication key (label `0x04`).
    pub srtcp_auth_key: [u8; 20],
    /// Derived 14-byte SRTCP session salt (label `0x05`).
    pub srtcp_salt: [u8; 14],
}

impl SrtpKeyDerivation {
    /// Derive all 6 SRTP/SRTCP session keys from a 16-byte master key and
    /// 14-byte master salt using RFC 3711 §4.3.1 AES-128-CM PRF (`kdr = 0`).
    #[must_use]
    pub fn derive(master_key: &[u8; 16], master_salt: &[u8; 14]) -> Self {
        let mut srtp_enc_key = [0u8; 16];
        let mut srtp_auth_key = [0u8; 20];
        let mut srtp_salt = [0u8; 14];
        let mut srtcp_enc_key = [0u8; 16];
        let mut srtcp_auth_key = [0u8; 20];
        let mut srtcp_salt = [0u8; 14];

        Self::prf_label(master_key, master_salt, 0x00, 0, &mut srtp_enc_key);
        Self::prf_label(master_key, master_salt, 0x01, 0, &mut srtp_auth_key);
        Self::prf_label(master_key, master_salt, 0x02, 0, &mut srtp_salt);
        Self::prf_label(master_key, master_salt, 0x03, 0, &mut srtcp_enc_key);
        Self::prf_label(master_key, master_salt, 0x04, 0, &mut srtcp_auth_key);
        Self::prf_label(master_key, master_salt, 0x05, 0, &mut srtcp_salt);

        Self {
            srtp_enc_key,
            srtp_auth_key,
            srtp_salt,
            srtcp_enc_key,
            srtcp_auth_key,
            srtcp_salt,
        }
    }

    /// RFC 3711 §4.3.1 PRF:
    /// `key_id = (label << 48) | r` (56-bit)
    /// `x = key_id XOR master_salt` (112-bit, left-aligned in 128-bit IV with 2 trailing zero bytes)
    /// `out = AES-128-CTR(master_key, x || 0x0000, zeros)`
    pub fn prf_label(
        master_key: &[u8; 16],
        master_salt: &[u8; 14],
        label: u8,
        index_div_kdr: u64,
        out: &mut [u8],
    ) {
        let mut x = *master_salt;
        let r_bytes = index_div_kdr.to_be_bytes(); // 8 bytes; low 6 bytes are 48-bit r
        x[7] ^= label;
        for i in 0..6 {
            x[8 + i] ^= r_bytes[2 + i];
        }
        let mut iv = [0u8; 16];
        iv[..14].copy_from_slice(&x);
        iv[14] = 0;
        iv[15] = 0;
        for b in out.iter_mut() {
            *b = 0;
        }
        aes128_ctr_xor(master_key, &iv, out);
    }
}

#[derive(Debug, Clone)]
struct SrtpSsrcState {
    initialized: bool,
    s_l: u16,
    roc: u32,
    replay_window: ReplayWindow64,
    srtcp_send_index: u32,
    srtcp_replay: ReplayWindow64,
}

impl Default for SrtpSsrcState {
    fn default() -> Self {
        Self {
            initialized: false,
            s_l: 0,
            roc: 0,
            replay_window: ReplayWindow64::new(),
            srtcp_send_index: 0,
            srtcp_replay: ReplayWindow64::new(),
        }
    }
}

/// RFC 3711 SRTP & SRTCP cryptographic session supporting per-SSRC ROC
/// estimation, 64-packet anti-replay protection, AES-128-CTR payload
/// encryption, and HMAC-SHA1-80 / HMAC-SHA1-32 authentication tags.
#[derive(Debug, Clone)]
pub struct SrtpSession {
    keys: SrtpKeyDerivation,
    profile: SrtpProtectionProfile,
    ssrc_states: HashMap<u32, SrtpSsrcState>,
}

impl SrtpSession {
    /// Create a new `SrtpSession` from master key, master salt, and protection profile.
    #[must_use]
    pub fn new(
        master_key: &[u8; 16],
        master_salt: &[u8; 14],
        profile: SrtpProtectionProfile,
    ) -> Self {
        Self {
            keys: SrtpKeyDerivation::derive(master_key, master_salt),
            profile,
            ssrc_states: HashMap::new(),
        }
    }

    /// Access the derived SRTP/SRTCP session keys.
    #[must_use]
    pub fn derived_keys(&self) -> &SrtpKeyDerivation {
        &self.keys
    }

    /// Return the current ROC (rollover counter) tracked for `ssrc`.
    #[must_use]
    pub fn current_roc(&self, ssrc: u32) -> u32 {
        self.ssrc_states.get(&ssrc).map_or(0, |s| s.roc)
    }

    /// Seed initial ROC and highest sequence number for an SSRC (useful for
    /// late-joining receivers or rollover boundary testing).
    pub fn set_ssrc_roc(&mut self, ssrc: u32, roc: u32, s_l: u16) {
        let st = self.ssrc_states.entry(ssrc).or_default();
        st.initialized = true;
        st.roc = roc;
        st.s_l = s_l;
    }

    /// RFC 3711 Appendix A ROC estimation: given current `(roc, s_l)` and
    /// incoming 16-bit `seq`, returns `(estimated_roc, 48_bit_index, updates_s_l)`.
    #[must_use]
    pub fn estimate_index(roc: u32, s_l: u16, seq: u16) -> (u32, u64, bool) {
        let v = if s_l < 32768 {
            if seq.wrapping_sub(s_l) > 32768 {
                if seq > s_l {
                    roc.wrapping_sub(1)
                } else {
                    roc
                }
            } else {
                roc
            }
        } else if s_l.wrapping_sub(32768) > seq {
            roc.wrapping_add(1)
        } else {
            roc
        };

        // Determine if (v, seq) is strictly newer than (roc, s_l).
        let is_newer = (v > roc && v.wrapping_sub(roc) < 0x8000_0000)
            || (v == roc && seq > s_l);
        let index = (u64::from(v) << 16) | u64::from(seq);
        (v, index, is_newer)
    }

    /// Compute RFC 3711 §4.1.1 SRTP AES-CM 128-bit IV:
    /// `IV = (k_s * 2^16) XOR (SSRC * 2^64) XOR (i * 2^16)`.
    fn build_srtp_iv(&self, ssrc: u32, index: u64) -> [u8; 16] {
        let mut iv = [0u8; 16];
        iv[..14].copy_from_slice(&self.keys.srtp_salt);
        let ssrc_bytes = ssrc.to_be_bytes();
        for i in 0..4 {
            iv[4 + i] ^= ssrc_bytes[i];
        }
        let idx_bytes = index.to_be_bytes(); // 8 bytes; low 6 bytes are 48-bit index
        for i in 0..6 {
            iv[8 + i] ^= idx_bytes[2 + i];
        }
        iv
    }

    /// Compute RFC 3711 §4.1.1 SRTCP AES-CM 128-bit IV:
    /// `IV = (k_s * 2^16) XOR (SSRC * 2^64) XOR (srtcp_index * 2^16)`.
    fn build_srtcp_iv(&self, ssrc: u32, srtcp_index: u32) -> [u8; 16] {
        let mut iv = [0u8; 16];
        iv[..14].copy_from_slice(&self.keys.srtcp_salt);
        let ssrc_bytes = ssrc.to_be_bytes();
        for i in 0..4 {
            iv[4 + i] ^= ssrc_bytes[i];
        }
        let idx_bytes = srtcp_index.to_be_bytes();
        for i in 0..4 {
            iv[10 + i] ^= idx_bytes[i];
        }
        iv
    }

    fn compute_auth_tag(key: &[u8; 20], data: &[u8], trailer: &[u8], tag_len: usize) -> Vec<u8> {
        let mut combined = Vec::with_capacity(data.len() + trailer.len());
        combined.extend_from_slice(data);
        combined.extend_from_slice(trailer);
        let full = hmac_sha1(key, &combined);
        full[..tag_len].to_vec()
    }

    /// Protect (encrypt payload + append HMAC-SHA1 tag) a raw RTP packet into SRTP.
    pub fn protect_rtp(&mut self, rtp_bytes: &[u8]) -> Result<Vec<u8>, WebRtcError> {
        let header_len = RtpPacket::parse_header_len(rtp_bytes)?;
        let seq = u16::from_be_bytes([rtp_bytes[2], rtp_bytes[3]]);
        let ssrc = u32::from_be_bytes([rtp_bytes[8], rtp_bytes[9], rtp_bytes[10], rtp_bytes[11]]);

        let st = self.ssrc_states.entry(ssrc).or_default();
        let (roc, index) = if !st.initialized {
            st.initialized = true;
            st.s_l = seq;
            (st.roc, (u64::from(st.roc) << 16) | u64::from(seq))
        } else {
            let (est_roc, idx, is_newer) = Self::estimate_index(st.roc, st.s_l, seq);
            if is_newer {
                st.roc = est_roc;
                st.s_l = seq;
            }
            (est_roc, idx)
        };

        let iv = self.build_srtp_iv(ssrc, index);
        let tag_len = self.profile.rtp_auth_tag_len();
        let mut out = Vec::with_capacity(rtp_bytes.len() + tag_len);
        out.extend_from_slice(rtp_bytes);
        aes128_ctr_xor(&self.keys.srtp_enc_key, &iv, &mut out[header_len..]);

        let tag = Self::compute_auth_tag(
            &self.keys.srtp_auth_key,
            &out,
            &roc.to_be_bytes(),
            tag_len,
        );
        out.extend_from_slice(&tag);
        Ok(out)
    }

    /// Unprotect (anti-replay check, constant-time MAC verification, AES-128-CTR
    /// decryption, ROC update) an incoming SRTP packet into plaintext RTP.
    pub fn unprotect_rtp(&mut self, srtp_bytes: &[u8]) -> Result<Vec<u8>, WebRtcError> {
        let tag_len = self.profile.rtp_auth_tag_len();
        if srtp_bytes.len() < 12 + tag_len {
            return Err(WebRtcError::BufferTooShort {
                expected: 12 + tag_len,
                actual: srtp_bytes.len(),
            });
        }
        let auth_portion = &srtp_bytes[..srtp_bytes.len() - tag_len];
        let recv_tag = &srtp_bytes[srtp_bytes.len() - tag_len..];
        let header_len = RtpPacket::parse_header_len(auth_portion)?;
        let seq = u16::from_be_bytes([auth_portion[2], auth_portion[3]]);
        let ssrc = u32::from_be_bytes([
            auth_portion[8],
            auth_portion[9],
            auth_portion[10],
            auth_portion[11],
        ]);

        let (est_roc, index, is_newer) = match self.ssrc_states.get(&ssrc) {
            Some(st) if st.initialized => {
                let (v, idx, newer) = Self::estimate_index(st.roc, st.s_l, seq);
                st.replay_window.check(idx)?;
                (v, idx, newer)
            }
            _ => (0u32, u64::from(seq), true),
        };

        let expected_tag = Self::compute_auth_tag(
            &self.keys.srtp_auth_key,
            auth_portion,
            &est_roc.to_be_bytes(),
            tag_len,
        );
        if !ct_eq(&expected_tag, recv_tag) {
            return Err(WebRtcError::SrtpAuthFailed);
        }

        let iv = self.build_srtp_iv(ssrc, index);
        let mut plaintext = auth_portion.to_vec();
        aes128_ctr_xor(&self.keys.srtp_enc_key, &iv, &mut plaintext[header_len..]);

        let st = self.ssrc_states.entry(ssrc).or_default();
        if !st.initialized {
            st.initialized = true;
            st.roc = est_roc;
            st.s_l = seq;
        } else if is_newer {
            st.roc = est_roc;
            st.s_l = seq;
        }
        st.replay_window.accept(index);
        Ok(plaintext)
    }

    /// Protect an RTCP compound packet into SRTCP (RFC 3711 §3.4).
    pub fn protect_rtcp(&mut self, rtcp_bytes: &[u8]) -> Result<Vec<u8>, WebRtcError> {
        if rtcp_bytes.len() < 8 {
            return Err(WebRtcError::BufferTooShort {
                expected: 8,
                actual: rtcp_bytes.len(),
            });
        }
        let ssrc = u32::from_be_bytes([rtcp_bytes[4], rtcp_bytes[5], rtcp_bytes[6], rtcp_bytes[7]]);
        let st = self.ssrc_states.entry(ssrc).or_default();
        let srtcp_index = st.srtcp_send_index & 0x7FFF_FFFF;
        st.srtcp_send_index = st.srtcp_send_index.wrapping_add(1) & 0x7FFF_FFFF;

        let iv = self.build_srtcp_iv(ssrc, srtcp_index);
        let tag_len = self.profile.rtcp_auth_tag_len();
        let mut out = Vec::with_capacity(rtcp_bytes.len() + 4 + tag_len);
        out.extend_from_slice(rtcp_bytes);
        // Encrypt everything after the fixed 8-byte RTCP header (RFC 3711 §3.4).
        aes128_ctr_xor(&self.keys.srtcp_enc_key, &iv, &mut out[8..]);
        let e_and_index = 0x8000_0000u32 | srtcp_index;
        out.extend_from_slice(&e_and_index.to_be_bytes());

        let tag = Self::compute_auth_tag(&self.keys.srtcp_auth_key, &out, &[], tag_len);
        out.extend_from_slice(&tag);
        Ok(out)
    }

    /// Unprotect an incoming SRTCP packet into plaintext RTCP.
    pub fn unprotect_rtcp(&mut self, srtcp_bytes: &[u8]) -> Result<Vec<u8>, WebRtcError> {
        let tag_len = self.profile.rtcp_auth_tag_len();
        if srtcp_bytes.len() < 8 + 4 + tag_len {
            return Err(WebRtcError::BufferTooShort {
                expected: 8 + 4 + tag_len,
                actual: srtcp_bytes.len(),
            });
        }
        let auth_end = srtcp_bytes.len() - tag_len;
        let auth_portion = &srtcp_bytes[..auth_end];
        let recv_tag = &srtcp_bytes[auth_end..];
        let ssrc = u32::from_be_bytes([
            auth_portion[4],
            auth_portion[5],
            auth_portion[6],
            auth_portion[7],
        ]);
        let e_and_index = u32::from_be_bytes([
            auth_portion[auth_end - 4],
            auth_portion[auth_end - 3],
            auth_portion[auth_end - 2],
            auth_portion[auth_end - 1],
        ]);
        let encrypted = (e_and_index & 0x8000_0000) != 0;
        let srtcp_index = e_and_index & 0x7FFF_FFFF;

        if let Some(st) = self.ssrc_states.get(&ssrc) {
            st.srtcp_replay.check(u64::from(srtcp_index))?;
        }

        let expected_tag =
            Self::compute_auth_tag(&self.keys.srtcp_auth_key, auth_portion, &[], tag_len);
        if !ct_eq(&expected_tag, recv_tag) {
            return Err(WebRtcError::SrtpAuthFailed);
        }

        let mut plaintext = auth_portion[..auth_end - 4].to_vec();
        if encrypted {
            let iv = self.build_srtcp_iv(ssrc, srtcp_index);
            aes128_ctr_xor(&self.keys.srtcp_enc_key, &iv, &mut plaintext[8..]);
        }

        let st = self.ssrc_states.entry(ssrc).or_default();
        st.srtcp_replay.accept(u64::from(srtcp_index));
        Ok(plaintext)
    }
}

// ============================================================================
// Section 5: RFC 4960 / RFC 3758 SCTP & RFC 8832 RTCDataChannel
// ============================================================================

/// RFC 8832 WebRTC Data Channel Establishment Protocol PPID (50).
pub const PPID_DCEP: u32 = 50;
/// RFC 8831 WebRTC String PPID (51).
pub const PPID_STRING: u32 = 51;
/// RFC 8831 WebRTC Binary PPID (53).
pub const PPID_BINARY: u32 = 53;
/// RFC 8831 WebRTC Empty String PPID (56).
pub const PPID_STRING_EMPTY: u32 = 56;
/// RFC 8831 WebRTC Empty Binary PPID (57).
pub const PPID_BINARY_EMPTY: u32 = 57;

const SCTP_CHUNK_DATA: u8 = 0;
const SCTP_CHUNK_INIT: u8 = 1;
const SCTP_CHUNK_INIT_ACK: u8 = 2;
const SCTP_CHUNK_SACK: u8 = 3;
const SCTP_CHUNK_HEARTBEAT: u8 = 4;
const SCTP_CHUNK_HEARTBEAT_ACK: u8 = 5;
const SCTP_CHUNK_ABORT: u8 = 6;
const SCTP_CHUNK_SHUTDOWN: u8 = 7;
const SCTP_CHUNK_SHUTDOWN_ACK: u8 = 8;
const SCTP_CHUNK_COOKIE_ECHO: u8 = 10;
const SCTP_CHUNK_COOKIE_ACK: u8 = 11;
const SCTP_CHUNK_FORWARD_TSN: u8 = 192;

/// SCTP DATA chunk flags (RFC 4960 §3.3.1).
pub const SCTP_DATA_FLAG_E: u8 = 0x01;
pub const SCTP_DATA_FLAG_B: u8 = 0x02;
pub const SCTP_DATA_FLAG_U: u8 = 0x04;

/// RFC 4960 common SCTP packet header (12 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SctpHeader {
    pub source_port: u16,
    pub dest_port: u16,
    pub verification_tag: u32,
    pub checksum: u32,
}

/// RFC 4960 / RFC 3758 SCTP chunk variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SctpChunk {
    /// DATA chunk (type 0).
    Data {
        flags: u8,
        tsn: u32,
        stream_id: u16,
        stream_seq: u16,
        ppid: u32,
        payload: Vec<u8>,
    },
    /// INIT chunk (type 1).
    Init {
        initiate_tag: u32,
        a_rwnd: u32,
        outbound_streams: u16,
        inbound_streams: u16,
        initial_tsn: u32,
    },
    /// INIT-ACK chunk (type 2).
    InitAck {
        initiate_tag: u32,
        a_rwnd: u32,
        outbound_streams: u16,
        inbound_streams: u16,
        initial_tsn: u32,
        cookie: Vec<u8>,
    },
    /// SACK chunk (type 3).
    Sack {
        cumulative_tsn_ack: u32,
        a_rwnd: u32,
        gap_ack_blocks: Vec<(u16, u16)>,
        duplicate_tsns: Vec<u32>,
    },
    /// HEARTBEAT chunk (type 4).
    Heartbeat(Vec<u8>),
    /// HEARTBEAT-ACK chunk (type 5).
    HeartbeatAck(Vec<u8>),
    /// ABORT chunk (type 6).
    Abort(Vec<u8>),
    /// SHUTDOWN chunk (type 7).
    Shutdown { cumulative_tsn_ack: u32 },
    /// SHUTDOWN-ACK chunk (type 8).
    ShutdownAck,
    /// COOKIE-ECHO chunk (type 10).
    CookieEcho(Vec<u8>),
    /// COOKIE-ACK chunk (type 11).
    CookieAck,
    /// RFC 3758 FORWARD-TSN chunk (type 192).
    ForwardTsn {
        new_cumulative_tsn: u32,
        streams: Vec<(u16, u16)>,
    },
}

impl SctpChunk {
    fn encode(&self, out: &mut Vec<u8>) -> Result<(), WebRtcError> {
        let (chunk_type, flags, value) = match self {
            Self::Data {
                flags,
                tsn,
                stream_id,
                stream_seq,
                ppid,
                payload,
            } => {
                let mut v = Vec::with_capacity(12 + payload.len());
                v.extend_from_slice(&tsn.to_be_bytes());
                v.extend_from_slice(&stream_id.to_be_bytes());
                v.extend_from_slice(&stream_seq.to_be_bytes());
                v.extend_from_slice(&ppid.to_be_bytes());
                v.extend_from_slice(payload);
                (SCTP_CHUNK_DATA, *flags, v)
            }
            Self::Init {
                initiate_tag,
                a_rwnd,
                outbound_streams,
                inbound_streams,
                initial_tsn,
            } => {
                let mut v = Vec::with_capacity(16);
                v.extend_from_slice(&initiate_tag.to_be_bytes());
                v.extend_from_slice(&a_rwnd.to_be_bytes());
                v.extend_from_slice(&outbound_streams.to_be_bytes());
                v.extend_from_slice(&inbound_streams.to_be_bytes());
                v.extend_from_slice(&initial_tsn.to_be_bytes());
                (SCTP_CHUNK_INIT, 0u8, v)
            }
            Self::InitAck {
                initiate_tag,
                a_rwnd,
                outbound_streams,
                inbound_streams,
                initial_tsn,
                cookie,
            } => {
                let mut v = Vec::with_capacity(20 + cookie.len());
                v.extend_from_slice(&initiate_tag.to_be_bytes());
                v.extend_from_slice(&a_rwnd.to_be_bytes());
                v.extend_from_slice(&outbound_streams.to_be_bytes());
                v.extend_from_slice(&inbound_streams.to_be_bytes());
                v.extend_from_slice(&initial_tsn.to_be_bytes());
                // State Cookie parameter (type 7)
                let param_len = (4 + cookie.len()) as u16;
                v.extend_from_slice(&7u16.to_be_bytes());
                v.extend_from_slice(&param_len.to_be_bytes());
                v.extend_from_slice(cookie);
                (SCTP_CHUNK_INIT_ACK, 0u8, v)
            }
            Self::Sack {
                cumulative_tsn_ack,
                a_rwnd,
                gap_ack_blocks,
                duplicate_tsns,
            } => {
                let mut v =
                    Vec::with_capacity(12 + gap_ack_blocks.len() * 4 + duplicate_tsns.len() * 4);
                v.extend_from_slice(&cumulative_tsn_ack.to_be_bytes());
                v.extend_from_slice(&a_rwnd.to_be_bytes());
                v.extend_from_slice(&(gap_ack_blocks.len() as u16).to_be_bytes());
                v.extend_from_slice(&(duplicate_tsns.len() as u16).to_be_bytes());
                for &(start, end) in gap_ack_blocks {
                    v.extend_from_slice(&start.to_be_bytes());
                    v.extend_from_slice(&end.to_be_bytes());
                }
                for &dup in duplicate_tsns {
                    v.extend_from_slice(&dup.to_be_bytes());
                }
                (SCTP_CHUNK_SACK, 0u8, v)
            }
            Self::Heartbeat(data) => (SCTP_CHUNK_HEARTBEAT, 0u8, data.clone()),
            Self::HeartbeatAck(data) => (SCTP_CHUNK_HEARTBEAT_ACK, 0u8, data.clone()),
            Self::Abort(cause) => (SCTP_CHUNK_ABORT, 0u8, cause.clone()),
            Self::Shutdown { cumulative_tsn_ack } => {
                (SCTP_CHUNK_SHUTDOWN, 0u8, cumulative_tsn_ack.to_be_bytes().to_vec())
            }
            Self::ShutdownAck => (SCTP_CHUNK_SHUTDOWN_ACK, 0u8, Vec::new()),
            Self::CookieEcho(cookie) => (SCTP_CHUNK_COOKIE_ECHO, 0u8, cookie.clone()),
            Self::CookieAck => (SCTP_CHUNK_COOKIE_ACK, 0u8, Vec::new()),
            Self::ForwardTsn {
                new_cumulative_tsn,
                streams,
            } => {
                let mut v = Vec::with_capacity(4 + streams.len() * 4);
                v.extend_from_slice(&new_cumulative_tsn.to_be_bytes());
                for &(sid, ssn) in streams {
                    v.extend_from_slice(&sid.to_be_bytes());
                    v.extend_from_slice(&ssn.to_be_bytes());
                }
                (SCTP_CHUNK_FORWARD_TSN, 0u8, v)
            }
        };

        let chunk_len = u16::try_from(4 + value.len()).map_err(|_| {
            WebRtcError::SctpError("SCTP chunk exceeds 65535 bytes".into())
        })?;
        out.push(chunk_type);
        out.push(flags);
        out.extend_from_slice(&chunk_len.to_be_bytes());
        out.extend_from_slice(&value);
        let pad = (4 - (value.len() % 4)) % 4;
        for _ in 0..pad {
            out.push(0);
        }
        Ok(())
    }

    fn decode(chunk_type: u8, flags: u8, value: &[u8]) -> Result<Self, WebRtcError> {
        match chunk_type {
            SCTP_CHUNK_DATA => {
                if value.len() < 12 {
                    return Err(WebRtcError::SctpError("truncated SCTP DATA chunk".into()));
                }
                let tsn = u32::from_be_bytes([value[0], value[1], value[2], value[3]]);
                let stream_id = u16::from_be_bytes([value[4], value[5]]);
                let stream_seq = u16::from_be_bytes([value[6], value[7]]);
                let ppid = u32::from_be_bytes([value[8], value[9], value[10], value[11]]);
                Ok(Self::Data {
                    flags,
                    tsn,
                    stream_id,
                    stream_seq,
                    ppid,
                    payload: value[12..].to_vec(),
                })
            }
            SCTP_CHUNK_INIT => {
                if value.len() < 16 {
                    return Err(WebRtcError::SctpError("truncated SCTP INIT chunk".into()));
                }
                Ok(Self::Init {
                    initiate_tag: u32::from_be_bytes([value[0], value[1], value[2], value[3]]),
                    a_rwnd: u32::from_be_bytes([value[4], value[5], value[6], value[7]]),
                    outbound_streams: u16::from_be_bytes([value[8], value[9]]),
                    inbound_streams: u16::from_be_bytes([value[10], value[11]]),
                    initial_tsn: u32::from_be_bytes([value[12], value[13], value[14], value[15]]),
                })
            }
            SCTP_CHUNK_INIT_ACK => {
                if value.len() < 16 {
                    return Err(WebRtcError::SctpError(
                        "truncated SCTP INIT-ACK chunk".into(),
                    ));
                }
                let initiate_tag = u32::from_be_bytes([value[0], value[1], value[2], value[3]]);
                let a_rwnd = u32::from_be_bytes([value[4], value[5], value[6], value[7]]);
                let outbound_streams = u16::from_be_bytes([value[8], value[9]]);
                let inbound_streams = u16::from_be_bytes([value[10], value[11]]);
                let initial_tsn = u32::from_be_bytes([value[12], value[13], value[14], value[15]]);
                let mut cookie = Vec::new();
                let mut poff = 16;
                while poff + 4 <= value.len() {
                    let ptype = u16::from_be_bytes([value[poff], value[poff + 1]]);
                    let plen = u16::from_be_bytes([value[poff + 2], value[poff + 3]]) as usize;
                    if plen < 4 || poff + plen > value.len() {
                        break;
                    }
                    if ptype == 7 {
                        cookie = value[poff + 4..poff + plen].to_vec();
                    }
                    poff += (plen + 3) & !3;
                }
                Ok(Self::InitAck {
                    initiate_tag,
                    a_rwnd,
                    outbound_streams,
                    inbound_streams,
                    initial_tsn,
                    cookie,
                })
            }
            SCTP_CHUNK_SACK => {
                if value.len() < 12 {
                    return Err(WebRtcError::SctpError("truncated SCTP SACK chunk".into()));
                }
                let cumulative_tsn_ack =
                    u32::from_be_bytes([value[0], value[1], value[2], value[3]]);
                let a_rwnd = u32::from_be_bytes([value[4], value[5], value[6], value[7]]);
                let num_gaps = u16::from_be_bytes([value[8], value[9]]) as usize;
                let num_dups = u16::from_be_bytes([value[10], value[11]]) as usize;
                let needed = 12 + num_gaps * 4 + num_dups * 4;
                if value.len() < needed {
                    return Err(WebRtcError::SctpError("truncated SCTP SACK body".into()));
                }
                let mut gap_ack_blocks = Vec::with_capacity(num_gaps);
                let mut off = 12;
                for _ in 0..num_gaps {
                    let s = u16::from_be_bytes([value[off], value[off + 1]]);
                    let e = u16::from_be_bytes([value[off + 2], value[off + 3]]);
                    gap_ack_blocks.push((s, e));
                    off += 4;
                }
                let mut duplicate_tsns = Vec::with_capacity(num_dups);
                for _ in 0..num_dups {
                    let d = u32::from_be_bytes([
                        value[off],
                        value[off + 1],
                        value[off + 2],
                        value[off + 3],
                    ]);
                    duplicate_tsns.push(d);
                    off += 4;
                }
                Ok(Self::Sack {
                    cumulative_tsn_ack,
                    a_rwnd,
                    gap_ack_blocks,
                    duplicate_tsns,
                })
            }
            SCTP_CHUNK_HEARTBEAT => Ok(Self::Heartbeat(value.to_vec())),
            SCTP_CHUNK_HEARTBEAT_ACK => Ok(Self::HeartbeatAck(value.to_vec())),
            SCTP_CHUNK_ABORT => Ok(Self::Abort(value.to_vec())),
            SCTP_CHUNK_SHUTDOWN => {
                if value.len() < 4 {
                    return Err(WebRtcError::SctpError(
                        "truncated SCTP SHUTDOWN chunk".into(),
                    ));
                }
                Ok(Self::Shutdown {
                    cumulative_tsn_ack: u32::from_be_bytes([value[0], value[1], value[2], value[3]]),
                })
            }
            SCTP_CHUNK_SHUTDOWN_ACK => Ok(Self::ShutdownAck),
            SCTP_CHUNK_COOKIE_ECHO => Ok(Self::CookieEcho(value.to_vec())),
            SCTP_CHUNK_COOKIE_ACK => Ok(Self::CookieAck),
            SCTP_CHUNK_FORWARD_TSN => {
                if value.len() < 4 {
                    return Err(WebRtcError::SctpError(
                        "truncated SCTP FORWARD-TSN chunk".into(),
                    ));
                }
                let new_cumulative_tsn =
                    u32::from_be_bytes([value[0], value[1], value[2], value[3]]);
                let mut streams = Vec::new();
                for pair in value[4..].as_chunks::<4>().0 {
                    let sid = u16::from_be_bytes([pair[0], pair[1]]);
                    let ssn = u16::from_be_bytes([pair[2], pair[3]]);
                    streams.push((sid, ssn));
                }
                Ok(Self::ForwardTsn {
                    new_cumulative_tsn,
                    streams,
                })
            }
            other => Err(WebRtcError::SctpError(format!(
                "unsupported SCTP chunk type {other}"
            ))),
        }
    }
}

/// Complete SCTP packet with common header and chunks, protected by CRC-32C.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SctpPacket {
    pub header: SctpHeader,
    pub chunks: Vec<SctpChunk>,
}

impl SctpPacket {
    /// Encode the SCTP packet and compute the RFC 4960 / RFC 3309 CRC-32C checksum.
    pub fn encode(&self) -> Result<Vec<u8>, WebRtcError> {
        let mut out = Vec::with_capacity(64);
        out.extend_from_slice(&self.header.source_port.to_be_bytes());
        out.extend_from_slice(&self.header.dest_port.to_be_bytes());
        out.extend_from_slice(&self.header.verification_tag.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes()); // checksum placeholder
        for chunk in &self.chunks {
            chunk.encode(&mut out)?;
        }
        // RFC 4960 Appendix B: CRC-32C stored in little-endian byte order in network header.
        let crc = crc32c_castagnoli(&out);
        out[8..12].copy_from_slice(&crc.to_le_bytes());
        Ok(out)
    }

    /// Decode an SCTP packet and verify its CRC-32C checksum.
    pub fn decode(buf: &[u8]) -> Result<Self, WebRtcError> {
        if buf.len() < 12 {
            return Err(WebRtcError::BufferTooShort {
                expected: 12,
                actual: buf.len(),
            });
        }
        let source_port = u16::from_be_bytes([buf[0], buf[1]]);
        let dest_port = u16::from_be_bytes([buf[2], buf[3]]);
        let verification_tag = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let recv_checksum = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);

        let mut verify_buf = buf.to_vec();
        verify_buf[8..12].copy_from_slice(&[0, 0, 0, 0]);
        let computed = crc32c_castagnoli(&verify_buf);
        if computed != recv_checksum {
            return Err(WebRtcError::SctpChecksumMismatch);
        }

        let mut chunks = Vec::new();
        let mut offset = 12;
        while offset < buf.len() {
            if offset + 4 > buf.len() {
                return Err(WebRtcError::SctpError("truncated SCTP chunk header".into()));
            }
            let ctype = buf[offset];
            let cflags = buf[offset + 1];
            let clen = u16::from_be_bytes([buf[offset + 2], buf[offset + 3]]) as usize;
            if clen < 4 || offset + clen > buf.len() {
                return Err(WebRtcError::SctpError(format!(
                    "invalid SCTP chunk length {clen}"
                )));
            }
            let val = &buf[offset + 4..offset + clen];
            chunks.push(SctpChunk::decode(ctype, cflags, val)?);
            let padded = (clen + 3) & !3;
            offset = (offset + padded).min(buf.len());
        }

        Ok(Self {
            header: SctpHeader {
                source_port,
                dest_port,
                verification_tag,
                checksum: recv_checksum,
            },
            chunks,
        })
    }
}

// ============================================================================
// RFC 8832 Data Channel Establishment Protocol (DCEP)
// ============================================================================

/// RFC 8832 §5.1 channel reliability & ordering mode byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DcepChannelType {
    /// Reliable, ordered (`0x00`).
    Reliable,
    /// Reliable, unordered (`0x80`).
    ReliableUnordered,
    /// Partial reliable by max retransmits, ordered (`0x01`).
    PartialReliableRexmit,
    /// Partial reliable by max retransmits, unordered (`0x81`).
    PartialReliableRexmitUnordered,
    /// Partial reliable by max packet lifetime (ms), ordered (`0x02`).
    PartialReliableTimed,
    /// Partial reliable by max packet lifetime (ms), unordered (`0x82`).
    PartialReliableTimedUnordered,
}

impl DcepChannelType {
    /// Convert to wire byte.
    #[must_use]
    pub fn as_u8(self) -> u8 {
        match self {
            Self::Reliable => 0x00,
            Self::ReliableUnordered => 0x80,
            Self::PartialReliableRexmit => 0x01,
            Self::PartialReliableRexmitUnordered => 0x81,
            Self::PartialReliableTimed => 0x02,
            Self::PartialReliableTimedUnordered => 0x82,
        }
    }

    /// Parse wire byte.
    pub fn from_u8(v: u8) -> Result<Self, WebRtcError> {
        match v {
            0x00 => Ok(Self::Reliable),
            0x80 => Ok(Self::ReliableUnordered),
            0x01 => Ok(Self::PartialReliableRexmit),
            0x81 => Ok(Self::PartialReliableRexmitUnordered),
            0x02 => Ok(Self::PartialReliableTimed),
            0x82 => Ok(Self::PartialReliableTimedUnordered),
            other => Err(WebRtcError::DataChannelError(format!(
                "unknown DCEP channel type 0x{other:02x}"
            ))),
        }
    }

    /// True if messages on this channel are delivered in order.
    #[must_use]
    pub fn is_ordered(self) -> bool {
        (self.as_u8() & 0x80) == 0
    }
}

/// RFC 8832 DCEP control message (`DATA_CHANNEL_OPEN` / `DATA_CHANNEL_ACK`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DcepMessage {
    /// `DATA_CHANNEL_OPEN` (type `0x03`).
    Open {
        channel_type: DcepChannelType,
        priority: u16,
        reliability_param: u32,
        label: String,
        protocol: String,
    },
    /// `DATA_CHANNEL_ACK` (type `0x02`).
    Ack,
}

impl DcepMessage {
    /// Encode to wire bytes (RFC 8832 §5.1 / §5.2).
    pub fn encode(&self) -> Result<Vec<u8>, WebRtcError> {
        match self {
            Self::Ack => Ok(vec![0x02]),
            Self::Open {
                channel_type,
                priority,
                reliability_param,
                label,
                protocol,
            } => {
                let label_bytes = label.as_bytes();
                let proto_bytes = protocol.as_bytes();
                let label_len = u16::try_from(label_bytes.len()).map_err(|_| {
                    WebRtcError::DataChannelError("DCEP label exceeds 65535 bytes".into())
                })?;
                let proto_len = u16::try_from(proto_bytes.len()).map_err(|_| {
                    WebRtcError::DataChannelError("DCEP protocol exceeds 65535 bytes".into())
                })?;
                let mut out = Vec::with_capacity(12 + label_bytes.len() + proto_bytes.len());
                out.push(0x03);
                out.push(channel_type.as_u8());
                out.extend_from_slice(&priority.to_be_bytes());
                out.extend_from_slice(&reliability_param.to_be_bytes());
                out.extend_from_slice(&label_len.to_be_bytes());
                out.extend_from_slice(&proto_len.to_be_bytes());
                out.extend_from_slice(label_bytes);
                out.extend_from_slice(proto_bytes);
                Ok(out)
            }
        }
    }

    /// Decode from wire bytes.
    pub fn decode(buf: &[u8]) -> Result<Self, WebRtcError> {
        if buf.is_empty() {
            return Err(WebRtcError::BufferTooShort {
                expected: 1,
                actual: 0,
            });
        }
        match buf[0] {
            0x02 => Ok(Self::Ack),
            0x03 => {
                if buf.len() < 12 {
                    return Err(WebRtcError::BufferTooShort {
                        expected: 12,
                        actual: buf.len(),
                    });
                }
                let channel_type = DcepChannelType::from_u8(buf[1])?;
                let priority = u16::from_be_bytes([buf[2], buf[3]]);
                let reliability_param = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
                let label_len = u16::from_be_bytes([buf[8], buf[9]]) as usize;
                let proto_len = u16::from_be_bytes([buf[10], buf[11]]) as usize;
                if 12 + label_len + proto_len > buf.len() {
                    return Err(WebRtcError::BufferTooShort {
                        expected: 12 + label_len + proto_len,
                        actual: buf.len(),
                    });
                }
                let label = String::from_utf8(buf[12..12 + label_len].to_vec()).map_err(|_| {
                    WebRtcError::DataChannelError("DCEP label is not valid UTF-8".into())
                })?;
                let protocol = String::from_utf8(
                    buf[12 + label_len..12 + label_len + proto_len].to_vec(),
                )
                .map_err(|_| {
                    WebRtcError::DataChannelError("DCEP protocol is not valid UTF-8".into())
                })?;
                Ok(Self::Open {
                    channel_type,
                    priority,
                    reliability_param,
                    label,
                    protocol,
                })
            }
            other => Err(WebRtcError::DataChannelError(format!(
                "unknown DCEP message type 0x{other:02x}"
            ))),
        }
    }
}

/// W3C `RTCDataChannelState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DataChannelState {
    Connecting,
    Open,
    Closing,
    Closed,
}

/// Configuration for creating an `RtcDataChannel` (W3C `RTCDataChannelInit`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataChannelConfig {
    /// Human-readable channel label.
    pub label: String,
    /// Optional subprotocol name.
    pub protocol: String,
    /// Whether messages must be delivered in order (default `true`).
    pub ordered: bool,
    /// Optional partial-reliability max retransmits (mutually exclusive with `max_packet_life_time_ms`).
    pub max_retransmits: Option<u16>,
    /// Optional partial-reliability max packet lifetime in milliseconds.
    pub max_packet_life_time_ms: Option<u32>,
    /// If `true`, channel is pre-negotiated out-of-band (no DCEP OPEN/ACK).
    pub negotiated: bool,
    /// Explicit stream ID (required if `negotiated == true`, optional otherwise).
    pub id: Option<u16>,
    /// DCEP priority weight (default 256 = normal).
    pub priority: u16,
    /// Initial `bufferedAmountLowThreshold` in bytes.
    pub buffered_amount_low_threshold: usize,
}

impl DataChannelConfig {
    /// Create a default reliable, ordered `DataChannelConfig` with `label`.
    #[must_use]
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            protocol: String::new(),
            ordered: true,
            max_retransmits: None,
            max_packet_life_time_ms: None,
            negotiated: false,
            id: None,
            priority: 256,
            buffered_amount_low_threshold: 0,
        }
    }

    /// Derive the corresponding RFC 8832 `DcepChannelType` and `reliability_param`.
    pub fn to_dcep_params(&self) -> Result<(DcepChannelType, u32), WebRtcError> {
        if self.max_retransmits.is_some() && self.max_packet_life_time_ms.is_some() {
            return Err(WebRtcError::DataChannelError(
                "maxRetransmits and maxPacketLifeTime are mutually exclusive".into(),
            ));
        }
        match (self.ordered, self.max_retransmits, self.max_packet_life_time_ms) {
            (true, None, None) => Ok((DcepChannelType::Reliable, 0)),
            (false, None, None) => Ok((DcepChannelType::ReliableUnordered, 0)),
            (true, Some(r), None) => Ok((DcepChannelType::PartialReliableRexmit, u32::from(r))),
            (false, Some(r), None) => {
                Ok((DcepChannelType::PartialReliableRexmitUnordered, u32::from(r)))
            }
            (true, None, Some(t)) => Ok((DcepChannelType::PartialReliableTimed, t)),
            (false, None, Some(t)) => Ok((DcepChannelType::PartialReliableTimedUnordered, t)),
            _ => unreachable!(),
        }
    }
}

/// Application message delivered over an `RtcDataChannel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataChannelMessage {
    /// UTF-8 text message (PPID 51 / 56).
    Text(String),
    /// Binary message (PPID 53 / 57).
    Binary(Vec<u8>),
}

/// Event emitted by `SctpAssociation` for upper-layer `RTCDataChannel` callbacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataChannelEvent {
    /// Channel transitioned to `Open` (either local DCEP ACK or remote OPEN).
    Open(u16),
    /// Application message received on `channel_id`.
    Message {
        channel_id: u16,
        message: DataChannelMessage,
    },
    /// `buffered_amount` crossed at or below `buffered_amount_low_threshold`.
    BufferedAmountLow(u16),
    /// Channel closed.
    Closed(u16),
}

/// An individual WebRTC `RTCDataChannel` endpoint state.
#[derive(Debug, Clone)]
pub struct RtcDataChannel {
    /// SCTP stream identifier (0..65534).
    pub id: u16,
    /// Channel configuration.
    pub config: DataChannelConfig,
    /// Lifecycle state.
    pub state: DataChannelState,
    /// Next outbound ordered Stream Sequence Number (SSN).
    pub next_send_ssn: u16,
    /// Next expected inbound ordered SSN.
    pub next_recv_ssn: u16,
    /// Bytes currently queued or in-flight awaiting SACK / abandonment.
    pub buffered_amount: usize,
    /// Threshold at or below which `BufferedAmountLow` fires when draining.
    pub buffered_amount_low_threshold: usize,
    /// Total application messages sent.
    pub messages_sent: u64,
    /// Total application messages received.
    pub messages_received: u64,
    /// Total application bytes sent.
    pub bytes_sent: u64,
    /// Total application bytes received.
    pub bytes_received: u64,
    /// Out-of-order receive buffer for ordered streams (keyed by SSN).
    reordered_recv: BTreeMap<u16, DataChannelMessage>,
}

impl RtcDataChannel {
    fn new(id: u16, config: DataChannelConfig, state: DataChannelState) -> Self {
        let low_thresh = config.buffered_amount_low_threshold;
        Self {
            id,
            config,
            state,
            next_send_ssn: 0,
            next_recv_ssn: 0,
            buffered_amount: 0,
            buffered_amount_low_threshold: low_thresh,
            messages_sent: 0,
            messages_received: 0,
            bytes_sent: 0,
            bytes_received: 0,
            reordered_recv: BTreeMap::new(),
        }
    }
}

/// SCTP association lifecycle state (RFC 4960 §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SctpState {
    Closed,
    CookieWait,
    CookieEchoed,
    Established,
    ShutdownPending,
    ShutdownSent,
}

#[derive(Debug, Clone)]
struct SentDataChunk {
    tsn: u32,
    stream_id: u16,
    stream_seq: u16,
    ppid: u32,
    flags: u8,
    payload: Vec<u8>,
    app_byte_len: usize,
    sent_at_ms: u64,
    next_rto_ms: u64,
    retransmits: u16,
    max_retransmits: Option<u16>,
    expires_at_ms: Option<u64>,
    acked: bool,
    abandoned: bool,
}

/// Serial-number arithmetic helper (RFC 1982): returns `true` if `a` is ahead of `b`.
#[must_use]
pub fn tsn_gt(a: u32, b: u32) -> bool {
    let diff = a.wrapping_sub(b);
    diff != 0 && diff < 0x8000_0000
}

/// Serial-number arithmetic helper (RFC 1982): returns `true` if `a >= b`.
#[must_use]
pub fn tsn_ge(a: u32, b: u32) -> bool {
    a == b || tsn_gt(a, b)
}

/// 16-bit SSN serial comparison: returns `true` if `a > b`.
fn ssn_gt(a: u16, b: u16) -> bool {
    let diff = a.wrapping_sub(b);
    diff != 0 && diff < 0x8000
}

/// RFC 4960 / RFC 3758 SCTP Association hosting RFC 8832 `RTCDataChannel`s.
#[derive(Debug, Clone)]
pub struct SctpAssociation {
    local_port: u16,
    remote_port: u16,
    local_vtag: u32,
    remote_vtag: u32,
    dtls_role: DtlsRole,
    state: SctpState,
    next_tsn: u32,
    peer_cumulative_tsn: Option<u32>,
    peer_received_gaps: BTreeSet<u32>,
    duplicate_tsns: Vec<u32>,
    local_rwnd: u32,
    remote_rwnd: u32,
    rto_ms: u64,
    in_flight: BTreeMap<u32, SentDataChunk>,
    channels: BTreeMap<u16, RtcDataChannel>,
    next_stream_id: u16,
    events: VecDeque<DataChannelEvent>,
    rng: DeterministicRng,
}

impl SctpAssociation {
    /// Create a new `SctpAssociation`.
    /// Per RFC 8832 §6, the DTLS client allocates even stream IDs (0, 2, 4...)
    /// and the DTLS server allocates odd stream IDs (1, 3, 5...).
    #[must_use]
    pub fn new(local_port: u16, remote_port: u16, dtls_role: DtlsRole, seed: u64) -> Self {
        let mut rng = DeterministicRng::new(seed);
        let local_vtag = rng.next_u32().max(1);
        let initial_tsn = rng.next_u32();
        let next_stream_id = match dtls_role {
            DtlsRole::Client => 0,
            DtlsRole::Server => 1,
        };
        Self {
            local_port,
            remote_port,
            local_vtag,
            remote_vtag: 0,
            dtls_role,
            state: SctpState::Closed,
            next_tsn: initial_tsn,
            peer_cumulative_tsn: None,
            peer_received_gaps: BTreeSet::new(),
            duplicate_tsns: Vec::new(),
            local_rwnd: 262_144,
            remote_rwnd: 262_144,
            rto_ms: 200,
            in_flight: BTreeMap::new(),
            channels: BTreeMap::new(),
            next_stream_id,
            events: VecDeque::new(),
            rng,
        }
    }

    /// Current SCTP association state.
    #[must_use]
    pub fn state(&self) -> SctpState {
        self.state
    }

    /// Configure SCTP retransmission timeout (RTO) in milliseconds.
    pub fn set_rto_ms(&mut self, rto_ms: u64) {
        self.rto_ms = rto_ms.max(10);
    }

    /// Initiate the 4-way SCTP handshake (`INIT` -> `INIT-ACK` -> `COOKIE-ECHO` -> `COOKIE-ACK`).
    pub fn initiate_handshake(&mut self) -> Result<Vec<u8>, WebRtcError> {
        let pkt = SctpPacket {
            header: SctpHeader {
                source_port: self.local_port,
                dest_port: self.remote_port,
                verification_tag: 0,
                checksum: 0,
            },
            chunks: vec![SctpChunk::Init {
                initiate_tag: self.local_vtag,
                a_rwnd: self.local_rwnd,
                outbound_streams: 1024,
                inbound_streams: 1024,
                initial_tsn: self.next_tsn,
            }],
        };
        self.state = SctpState::CookieWait;
        pkt.encode()
    }

    /// Create a new `RTCDataChannel` and (unless `negotiated == true`) return
    /// the outbound SCTP packet carrying the DCEP `DATA_CHANNEL_OPEN` message.
    pub fn create_data_channel(
        &mut self,
        config: DataChannelConfig,
        now_ms: u64,
    ) -> Result<(u16, Option<Vec<u8>>), WebRtcError> {
        let (dcep_type, reliability_param) = config.to_dcep_params()?;
        let channel_id = if let Some(explicit_id) = config.id {
            if self.channels.contains_key(&explicit_id) {
                return Err(WebRtcError::DataChannelError(format!(
                    "data channel id {explicit_id} already in use"
                )));
            }
            explicit_id
        } else {
            let mut id = self.next_stream_id;
            while self.channels.contains_key(&id) {
                id = id.wrapping_add(2);
            }
            self.next_stream_id = id.wrapping_add(2);
            id
        };

        if config.negotiated {
            let dc = RtcDataChannel::new(channel_id, config, DataChannelState::Open);
            self.channels.insert(channel_id, dc);
            self.events.push_back(DataChannelEvent::Open(channel_id));
            return Ok((channel_id, None));
        }

        let dcep = DcepMessage::Open {
            channel_type: dcep_type,
            priority: config.priority,
            reliability_param,
            label: config.label.clone(),
            protocol: config.protocol.clone(),
        };
        let dcep_bytes = dcep.encode()?;
        let dc = RtcDataChannel::new(channel_id, config, DataChannelState::Connecting);
        self.channels.insert(channel_id, dc);

        // DCEP OPEN is sent ordered & reliable with PPID_DCEP (RFC 8832 §6).
        let pkt = self.emit_data_chunk(
            channel_id,
            PPID_DCEP,
            true,
            None,
            None,
            dcep_bytes,
            0,
            now_ms,
        )?;
        Ok((channel_id, Some(pkt)))
    }

    /// Look up a channel by ID.
    #[must_use]
    pub fn data_channel(&self, channel_id: u16) -> Option<&RtcDataChannel> {
        self.channels.get(&channel_id)
    }

    /// Current `bufferedAmount` (in bytes) for `channel_id`.
    #[must_use]
    pub fn buffered_amount(&self, channel_id: u16) -> usize {
        self.channels
            .get(&channel_id)
            .map_or(0, |dc| dc.buffered_amount)
    }

    /// Set `bufferedAmountLowThreshold` for `channel_id`.
    pub fn set_buffered_amount_low_threshold(
        &mut self,
        channel_id: u16,
        threshold: usize,
    ) -> Result<(), WebRtcError> {
        let dc = self.channels.get_mut(&channel_id).ok_or_else(|| {
            WebRtcError::DataChannelError(format!("unknown data channel {channel_id}"))
        })?;
        dc.buffered_amount_low_threshold = threshold;
        Ok(())
    }

    /// Send a UTF-8 text message on `channel_id`.
    pub fn send_text(
        &mut self,
        channel_id: u16,
        text: &str,
        now_ms: u64,
    ) -> Result<Vec<u8>, WebRtcError> {
        let (ppid, payload) = if text.is_empty() {
            (PPID_STRING_EMPTY, vec![0u8])
        } else {
            (PPID_STRING, text.as_bytes().to_vec())
        };
        self.send_app_payload(channel_id, ppid, payload, text.len(), now_ms)
    }

    /// Send a binary message on `channel_id`.
    pub fn send_binary(
        &mut self,
        channel_id: u16,
        data: &[u8],
        now_ms: u64,
    ) -> Result<Vec<u8>, WebRtcError> {
        let (ppid, payload) = if data.is_empty() {
            (PPID_BINARY_EMPTY, vec![0u8])
        } else {
            (PPID_BINARY, data.to_vec())
        };
        self.send_app_payload(channel_id, ppid, payload, data.len(), now_ms)
    }

    fn send_app_payload(
        &mut self,
        channel_id: u16,
        ppid: u32,
        payload: Vec<u8>,
        app_byte_len: usize,
        now_ms: u64,
    ) -> Result<Vec<u8>, WebRtcError> {
        if self.state != SctpState::Established {
            return Err(WebRtcError::SctpError(
                "SCTP association not established".into(),
            ));
        }
        let (ordered, max_rexmit, max_life) = {
            let dc = self.channels.get_mut(&channel_id).ok_or_else(|| {
                WebRtcError::DataChannelError(format!("unknown data channel {channel_id}"))
            })?;
            if dc.state != DataChannelState::Open {
                return Err(WebRtcError::DataChannelError(format!(
                    "data channel {channel_id} is not Open (state={:?})",
                    dc.state
                )));
            }
            dc.buffered_amount = dc.buffered_amount.saturating_add(app_byte_len);
            dc.messages_sent += 1;
            dc.bytes_sent += app_byte_len as u64;
            (
                dc.config.ordered,
                dc.config.max_retransmits,
                dc.config.max_packet_life_time_ms,
            )
        };
        self.emit_data_chunk(
            channel_id,
            ppid,
            ordered,
            max_rexmit,
            max_life,
            payload,
            app_byte_len,
            now_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_data_chunk(
        &mut self,
        stream_id: u16,
        ppid: u32,
        ordered: bool,
        max_retransmits: Option<u16>,
        max_packet_life_time_ms: Option<u32>,
        payload: Vec<u8>,
        app_byte_len: usize,
        now_ms: u64,
    ) -> Result<Vec<u8>, WebRtcError> {
        let tsn = self.next_tsn;
        self.next_tsn = self.next_tsn.wrapping_add(1);

        let (flags, stream_seq) = if ordered {
            let dc = self.channels.get_mut(&stream_id).ok_or_else(|| {
                WebRtcError::DataChannelError(format!("unknown data channel {stream_id}"))
            })?;
            let ssn = dc.next_send_ssn;
            dc.next_send_ssn = dc.next_send_ssn.wrapping_add(1);
            (SCTP_DATA_FLAG_B | SCTP_DATA_FLAG_E, ssn)
        } else {
            (SCTP_DATA_FLAG_U | SCTP_DATA_FLAG_B | SCTP_DATA_FLAG_E, 0)
        };

        let expires_at_ms = max_packet_life_time_ms.map(|ms| now_ms.saturating_add(u64::from(ms)));
        let chunk = SctpChunk::Data {
            flags,
            tsn,
            stream_id,
            stream_seq,
            ppid,
            payload: payload.clone(),
        };
        self.in_flight.insert(
            tsn,
            SentDataChunk {
                tsn,
                stream_id,
                stream_seq,
                ppid,
                flags,
                payload,
                app_byte_len,
                sent_at_ms: now_ms,
                next_rto_ms: now_ms.saturating_add(self.rto_ms),
                retransmits: 0,
                max_retransmits,
                expires_at_ms,
                acked: false,
                abandoned: false,
            },
        );
        self.build_packet(vec![chunk])
    }

    /// Close a data channel locally.
    pub fn close_data_channel(&mut self, channel_id: u16) -> Result<(), WebRtcError> {
        let dc = self.channels.get_mut(&channel_id).ok_or_else(|| {
            WebRtcError::DataChannelError(format!("unknown data channel {channel_id}"))
        })?;
        dc.state = DataChannelState::Closed;
        dc.buffered_amount = 0;
        self.events.push_back(DataChannelEvent::Closed(channel_id));
        Ok(())
    }

    /// Drain all queued `DataChannelEvent`s.
    pub fn drain_events(&mut self) -> Vec<DataChannelEvent> {
        self.events.drain(..).collect()
    }

    /// Number of currently unacknowledged in-flight DATA chunks.
    #[must_use]
    pub fn in_flight_count(&self) -> usize {
        self.in_flight
            .values()
            .filter(|c| !c.acked && !c.abandoned)
            .count()
    }

    /// Poll timers for retransmissions and PR-SCTP (RFC 3758) partial-reliable
    /// abandonment (`maxRetransmits` / `maxPacketLifeTime`), returning any
    /// outbound SCTP packets (retransmitted DATA chunks and/or FORWARD-TSN).
    pub fn poll_timers(&mut self, now_ms: u64) -> Result<Vec<Vec<u8>>, WebRtcError> {
        if self.state != SctpState::Established {
            return Ok(Vec::new());
        }
        let mut outbound = Vec::new();
        let mut newly_abandoned_streams: Vec<(u16, u16)> = Vec::new();
        let mut highest_abandoned_tsn: Option<u32> = None;

        let tsns: Vec<u32> = self.in_flight.keys().copied().collect();
        for tsn in tsns {
            let Some(chunk) = self.in_flight.get_mut(&tsn) else {
                continue;
            };
            if chunk.acked || chunk.abandoned {
                continue;
            }
            let expired_by_time = chunk.expires_at_ms.is_some_and(|exp| now_ms >= exp);
            let expired_by_rexmit = chunk
                .max_retransmits
                .is_some_and(|max_r| chunk.retransmits >= max_r && now_ms >= chunk.next_rto_ms);

            if expired_by_time || expired_by_rexmit {
                chunk.abandoned = true;
                let stream_id = chunk.stream_id;
                let ssn = chunk.stream_seq;
                let ordered = (chunk.flags & SCTP_DATA_FLAG_U) == 0;
                let app_len = chunk.app_byte_len;
                let c_tsn = chunk.tsn;
                if ordered {
                    newly_abandoned_streams.push((stream_id, ssn));
                }
                highest_abandoned_tsn = Some(match highest_abandoned_tsn {
                    None => c_tsn,
                    Some(prev) => {
                        if tsn_gt(c_tsn, prev) {
                            c_tsn
                        } else {
                            prev
                        }
                    }
                });
                self.release_buffered_bytes(stream_id, app_len);
                continue;
            }

            if now_ms >= chunk.next_rto_ms {
                chunk.retransmits = chunk.retransmits.saturating_add(1);
                chunk.sent_at_ms = now_ms;
                let backoff = self.rto_ms.saturating_mul(1u64 << chunk.retransmits.min(4));
                chunk.next_rto_ms = now_ms.saturating_add(backoff);
                let data_chunk = SctpChunk::Data {
                    flags: chunk.flags,
                    tsn: chunk.tsn,
                    stream_id: chunk.stream_id,
                    stream_seq: chunk.stream_seq,
                    ppid: chunk.ppid,
                    payload: chunk.payload.clone(),
                };
                outbound.push(self.build_packet(vec![data_chunk])?);
            }
        }

        if let Some(new_cum_tsn) = highest_abandoned_tsn {
            // Prune abandoned chunks up to new_cum_tsn and emit FORWARD-TSN.
            self.in_flight
                .retain(|&tsn, c| !(c.abandoned && tsn_ge(new_cum_tsn, tsn)));
            let fwd = SctpChunk::ForwardTsn {
                new_cumulative_tsn: new_cum_tsn,
                streams: newly_abandoned_streams,
            };
            outbound.push(self.build_packet(vec![fwd])?);
        }

        Ok(outbound)
    }

    /// Process an incoming SCTP packet and return any outbound reply packets
    /// (handshake replies, SACKs, DCEP ACKs, HEARTBEAT-ACKs).
    pub fn handle_packet(
        &mut self,
        bytes: &[u8],
        now_ms: u64,
    ) -> Result<Vec<Vec<u8>>, WebRtcError> {
        let pkt = SctpPacket::decode(bytes)?;
        let is_init = pkt
            .chunks
            .first()
            .is_some_and(|c| matches!(c, SctpChunk::Init { .. }));
        if !is_init
            && self.state != SctpState::Closed
            && pkt.header.verification_tag != self.local_vtag
        {
            return Err(WebRtcError::SctpError(format!(
                "verification tag mismatch: expected 0x{:08x}, got 0x{:08x}",
                self.local_vtag, pkt.header.verification_tag
            )));
        }

        let mut replies = Vec::new();
        let mut need_sack = false;

        for chunk in pkt.chunks {
            match chunk {
                SctpChunk::Init {
                    initiate_tag,
                    a_rwnd,
                    initial_tsn,
                    ..
                } => {
                    self.remote_vtag = initiate_tag;
                    self.remote_rwnd = a_rwnd;
                    self.peer_cumulative_tsn = Some(initial_tsn.wrapping_sub(1));
                    let mut cookie = [0u8; 16];
                    self.rng.fill_bytes(&mut cookie);
                    let reply = SctpPacket {
                        header: SctpHeader {
                            source_port: self.local_port,
                            dest_port: self.remote_port,
                            verification_tag: self.remote_vtag,
                            checksum: 0,
                        },
                        chunks: vec![SctpChunk::InitAck {
                            initiate_tag: self.local_vtag,
                            a_rwnd: self.local_rwnd,
                            outbound_streams: 1024,
                            inbound_streams: 1024,
                            initial_tsn: self.next_tsn,
                            cookie: cookie.to_vec(),
                        }],
                    };
                    replies.push(reply.encode()?);
                }
                SctpChunk::InitAck {
                    initiate_tag,
                    a_rwnd,
                    initial_tsn,
                    cookie,
                    ..
                } => {
                    self.remote_vtag = initiate_tag;
                    self.remote_rwnd = a_rwnd;
                    self.peer_cumulative_tsn = Some(initial_tsn.wrapping_sub(1));
                    self.state = SctpState::CookieEchoed;
                    replies.push(self.build_packet(vec![SctpChunk::CookieEcho(cookie)])?);
                }
                SctpChunk::CookieEcho(_) => {
                    self.state = SctpState::Established;
                    replies.push(self.build_packet(vec![SctpChunk::CookieAck])?);
                }
                SctpChunk::CookieAck => {
                    self.state = SctpState::Established;
                }
                SctpChunk::Heartbeat(data) => {
                    replies.push(self.build_packet(vec![SctpChunk::HeartbeatAck(data)])?);
                }
                SctpChunk::HeartbeatAck(_) => {}
                SctpChunk::Shutdown { .. } => {
                    self.state = SctpState::Closed;
                    replies.push(self.build_packet(vec![SctpChunk::ShutdownAck])?);
                }
                SctpChunk::ShutdownAck | SctpChunk::Abort(_) => {
                    self.state = SctpState::Closed;
                }
                SctpChunk::Sack {
                    cumulative_tsn_ack,
                    a_rwnd,
                    gap_ack_blocks,
                    ..
                } => {
                    self.remote_rwnd = a_rwnd;
                    self.process_sack(cumulative_tsn_ack, &gap_ack_blocks);
                }
                SctpChunk::ForwardTsn {
                    new_cumulative_tsn,
                    streams,
                } => {
                    self.process_forward_tsn(new_cumulative_tsn, &streams);
                    need_sack = true;
                }
                SctpChunk::Data {
                    flags,
                    tsn,
                    stream_id,
                    stream_seq,
                    ppid,
                    payload,
                } => {
                    need_sack = true;
                    let is_dup = self.record_received_tsn(tsn);
                    if !is_dup {
                        let extra = self.deliver_data_chunk(
                            flags, stream_id, stream_seq, ppid, payload, now_ms,
                        )?;
                        replies.extend(extra);
                    }
                }
            }
        }

        if need_sack {
            replies.push(self.build_sack_packet()?);
        }
        Ok(replies)
    }

    fn process_sack(&mut self, cumulative_tsn_ack: u32, gap_ack_blocks: &[(u16, u16)]) {
        let mut to_release = Vec::new();
        let mut acked_tsns = Vec::new();

        for (&tsn, chunk) in &mut self.in_flight {
            if chunk.acked {
                continue;
            }
            let cum_acked = tsn_ge(cumulative_tsn_ack, tsn);
            let gap_acked = gap_ack_blocks.iter().any(|&(start, end)| {
                let s = cumulative_tsn_ack.wrapping_add(u32::from(start));
                let e = cumulative_tsn_ack.wrapping_add(u32::from(end));
                tsn_ge(tsn, s) && tsn_ge(e, tsn)
            });
            if cum_acked || gap_acked {
                chunk.acked = true;
                to_release.push((chunk.stream_id, chunk.app_byte_len));
                if cum_acked {
                    acked_tsns.push(tsn);
                }
            }
        }

        for tsn in acked_tsns {
            self.in_flight.remove(&tsn);
        }
        for (sid, len) in to_release {
            self.release_buffered_bytes(sid, len);
        }
    }

    fn release_buffered_bytes(&mut self, stream_id: u16, bytes: usize) {
        if bytes == 0 {
            return;
        }
        if let Some(dc) = self.channels.get_mut(&stream_id) {
            let prev = dc.buffered_amount;
            dc.buffered_amount = dc.buffered_amount.saturating_sub(bytes);
            if prev > dc.buffered_amount_low_threshold
                && dc.buffered_amount <= dc.buffered_amount_low_threshold
            {
                self.events
                    .push_back(DataChannelEvent::BufferedAmountLow(stream_id));
            }
        }
    }

    fn record_received_tsn(&mut self, tsn: u32) -> bool {
        let Some(cum) = self.peer_cumulative_tsn else {
            self.peer_cumulative_tsn = Some(tsn);
            return false;
        };
        if tsn_ge(cum, tsn) {
            self.duplicate_tsns.push(tsn);
            return true;
        }
        if tsn == cum.wrapping_add(1) {
            let mut new_cum = tsn;
            while self.peer_received_gaps.remove(&new_cum.wrapping_add(1)) {
                new_cum = new_cum.wrapping_add(1);
            }
            self.peer_cumulative_tsn = Some(new_cum);
            false
        } else if !self.peer_received_gaps.insert(tsn) {
            self.duplicate_tsns.push(tsn);
            true
        } else {
            false
        }
    }

    fn process_forward_tsn(&mut self, new_cum: u32, streams: &[(u16, u16)]) {
        if let Some(cum) = self.peer_cumulative_tsn {
            if tsn_gt(new_cum, cum) {
                self.peer_cumulative_tsn = Some(new_cum);
                self.peer_received_gaps.retain(|&t| tsn_gt(t, new_cum));
                // Advance further if buffered gap TSNs are now contiguous.
                let mut cur = new_cum;
                while self.peer_received_gaps.remove(&cur.wrapping_add(1)) {
                    cur = cur.wrapping_add(1);
                }
                self.peer_cumulative_tsn = Some(cur);
            }
        } else {
            self.peer_cumulative_tsn = Some(new_cum);
        }

        // Advance ordered stream next_recv_ssn past any abandoned SSN and flush queued items.
        for &(sid, abandoned_ssn) in streams {
            let mut delivered = Vec::new();
            if let Some(dc) = self.channels.get_mut(&sid) {
                let target = abandoned_ssn.wrapping_add(1);
                if ssn_gt(target, dc.next_recv_ssn) {
                    dc.next_recv_ssn = target;
                }
                while let Some(msg) = dc.reordered_recv.remove(&dc.next_recv_ssn) {
                    dc.next_recv_ssn = dc.next_recv_ssn.wrapping_add(1);
                    delivered.push(msg);
                }
            }
            for msg in delivered {
                self.events.push_back(DataChannelEvent::Message {
                    channel_id: sid,
                    message: msg,
                });
            }
        }
    }

    fn deliver_data_chunk(
        &mut self,
        flags: u8,
        stream_id: u16,
        stream_seq: u16,
        ppid: u32,
        payload: Vec<u8>,
        now_ms: u64,
    ) -> Result<Vec<Vec<u8>>, WebRtcError> {
        let mut replies = Vec::new();
        let ordered = (flags & SCTP_DATA_FLAG_U) == 0;

        if ppid == PPID_DCEP {
            let dcep = DcepMessage::decode(&payload)?;
            match dcep {
                DcepMessage::Open {
                    channel_type,
                    priority,
                    reliability_param,
                    label,
                    protocol,
                } => {
                    let (max_retransmits, max_packet_life_time_ms) = match channel_type {
                        DcepChannelType::PartialReliableRexmit
                        | DcepChannelType::PartialReliableRexmitUnordered => {
                            (Some(reliability_param as u16), None)
                        }
                        DcepChannelType::PartialReliableTimed
                        | DcepChannelType::PartialReliableTimedUnordered => {
                            (None, Some(reliability_param))
                        }
                        _ => (None, None),
                    };
                    let cfg = DataChannelConfig {
                        label,
                        protocol,
                        ordered: channel_type.is_ordered(),
                        max_retransmits,
                        max_packet_life_time_ms,
                        negotiated: false,
                        id: Some(stream_id),
                        priority,
                        buffered_amount_low_threshold: 0,
                    };
                    let mut dc = RtcDataChannel::new(stream_id, cfg, DataChannelState::Open);
                    if ordered {
                        dc.next_recv_ssn = stream_seq.wrapping_add(1);
                    }
                    self.channels.insert(stream_id, dc);
                    self.events.push_back(DataChannelEvent::Open(stream_id));

                    // Reply with DCEP ACK (RFC 8832 §6).
                    let ack_bytes = DcepMessage::Ack.encode()?;
                    let ack_pkt = self.emit_data_chunk(
                        stream_id,
                        PPID_DCEP,
                        true,
                        None,
                        None,
                        ack_bytes,
                        0,
                        now_ms,
                    )?;
                    replies.push(ack_pkt);
                }
                DcepMessage::Ack => {
                    if let Some(dc) = self.channels.get_mut(&stream_id) {
                        if ordered {
                            dc.next_recv_ssn = stream_seq.wrapping_add(1);
                        }
                        if dc.state == DataChannelState::Connecting {
                            dc.state = DataChannelState::Open;
                            self.events.push_back(DataChannelEvent::Open(stream_id));
                        }
                    }
                }
            }
            return Ok(replies);
        }

        let msg = match ppid {
            PPID_STRING => {
                let s = String::from_utf8(payload).map_err(|_| {
                    WebRtcError::DataChannelError("invalid UTF-8 in STRING message".into())
                })?;
                DataChannelMessage::Text(s)
            }
            PPID_STRING_EMPTY => DataChannelMessage::Text(String::new()),
            PPID_BINARY => DataChannelMessage::Binary(payload),
            PPID_BINARY_EMPTY => DataChannelMessage::Binary(Vec::new()),
            other => {
                return Err(WebRtcError::DataChannelError(format!(
                    "unsupported WebRTC DataChannel PPID {other}"
                )));
            }
        };

        let msg_byte_len = match &msg {
            DataChannelMessage::Text(s) => s.len(),
            DataChannelMessage::Binary(b) => b.len(),
        };

        let mut ready_messages = Vec::new();
        if let Some(dc) = self.channels.get_mut(&stream_id) {
            dc.messages_received += 1;
            dc.bytes_received += msg_byte_len as u64;
            if !ordered {
                ready_messages.push(msg);
            } else if stream_seq == dc.next_recv_ssn {
                ready_messages.push(msg);
                dc.next_recv_ssn = dc.next_recv_ssn.wrapping_add(1);
                while let Some(queued) = dc.reordered_recv.remove(&dc.next_recv_ssn) {
                    dc.next_recv_ssn = dc.next_recv_ssn.wrapping_add(1);
                    ready_messages.push(queued);
                }
            } else if ssn_gt(stream_seq, dc.next_recv_ssn) {
                dc.reordered_recv.insert(stream_seq, msg);
            }
        }

        for m in ready_messages {
            self.events.push_back(DataChannelEvent::Message {
                channel_id: stream_id,
                message: m,
            });
        }

        Ok(replies)
    }

    fn build_sack_packet(&mut self) -> Result<Vec<u8>, WebRtcError> {
        let cum = self.peer_cumulative_tsn.unwrap_or(0);
        // Compress peer_received_gaps into contiguous (start_offset, end_offset) blocks.
        let mut offsets: Vec<u16> = self
            .peer_received_gaps
            .iter()
            .filter_map(|&t| {
                let d = t.wrapping_sub(cum);
                if d > 0 && d <= u32::from(u16::MAX) {
                    Some(d as u16)
                } else {
                    None
                }
            })
            .collect();
        offsets.sort_unstable();

        let mut gaps = Vec::new();
        let mut i = 0;
        while i < offsets.len() {
            let start = offsets[i];
            let mut end = start;
            while i + 1 < offsets.len() && offsets[i + 1] == end + 1 {
                i += 1;
                end = offsets[i];
            }
            gaps.push((start, end));
            i += 1;
        }

        let dups = std::mem::take(&mut self.duplicate_tsns);
        let sack = SctpChunk::Sack {
            cumulative_tsn_ack: cum,
            a_rwnd: self.local_rwnd,
            gap_ack_blocks: gaps,
            duplicate_tsns: dups,
        };
        self.build_packet(vec![sack])
    }

    fn build_packet(&self, chunks: Vec<SctpChunk>) -> Result<Vec<u8>, WebRtcError> {
        SctpPacket {
            header: SctpHeader {
                source_port: self.local_port,
                dest_port: self.remote_port,
                verification_tag: self.remote_vtag,
                checksum: 0,
            },
            chunks,
        }
        .encode()
    }

    /// Return DTLS role used for stream ID parity.
    #[must_use]
    pub fn dtls_role(&self) -> DtlsRole {
        self.dtls_role
    }
}

// ============================================================================
// Section 6: RFC 7983 Packet Demultiplexer & Unified WebRtcTransport Session
// ============================================================================

/// RFC 7983 multiplexed UDP datagram classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DemuxPacketKind {
    /// STUN / TURN packet (first byte `0..=3` with magic cookie).
    Stun,
    /// DTLS record (first byte `20..=63`).
    Dtls,
    /// RTP media packet (first byte `128..=191`, PT outside `192..=223`).
    Rtp,
    /// RTCP control packet (first byte `128..=191`, PT in `192..=223`).
    Rtcp,
    /// Unrecognized datagram.
    Unknown,
}

/// Classify a multiplexed WebRTC UDP datagram per RFC 7983 & RFC 5761.
#[must_use]
pub fn demux_webrtc_packet(buf: &[u8]) -> DemuxPacketKind {
    if StunMessage::is_stun_packet(buf) {
        DemuxPacketKind::Stun
    } else if DtlsRecord::is_dtls_packet(buf) {
        DemuxPacketKind::Dtls
    } else if RtpPacket::is_rtcp(buf) {
        DemuxPacketKind::Rtcp
    } else if RtpPacket::is_rtp_or_rtcp(buf) {
        DemuxPacketKind::Rtp
    } else {
        DemuxPacketKind::Unknown
    }
}

/// Unified end-to-end WebRTC peer transport combining ICE, DTLS, SRTP/SRTCP,
/// and SCTP/`RTCDataChannel` over a single multiplexed transport path.
#[derive(Debug, Clone)]
pub struct WebRtcTransport {
    /// RFC 8445 ICE agent.
    pub ice: IceAgent,
    /// RFC 6347 DTLS 1.2 transport.
    pub dtls: DtlsTransport,
    /// Outbound SRTP/SRTCP cryptographic session (initialized after DTLS).
    pub srtp_send: Option<SrtpSession>,
    /// Inbound SRTP/SRTCP cryptographic session (initialized after DTLS).
    pub srtp_recv: Option<SrtpSession>,
    /// RFC 4960 / RFC 8832 SCTP + DataChannel association.
    pub sctp: SctpAssociation,
}

impl WebRtcTransport {
    /// Construct a new unified `WebRtcTransport`.
    #[must_use]
    pub fn new(
        ice_config: IceConfig,
        dtls_role: DtlsRole,
        local_cert_der: Vec<u8>,
        expected_remote_fingerprint: Option<DtlsFingerprint>,
        sctp_port: u16,
        seed: u64,
    ) -> Self {
        Self {
            ice: IceAgent::new(ice_config),
            dtls: DtlsTransport::new(dtls_role, local_cert_der, expected_remote_fingerprint, seed),
            srtp_send: None,
            srtp_recv: None,
            sctp: SctpAssociation::new(sctp_port, sctp_port, dtls_role, seed ^ 0x55AA_55AA),
        }
    }

    /// Initialize `srtp_send` and `srtp_recv` once DTLS reaches `Established`.
    pub fn initialize_srtp_from_dtls(&mut self) -> Result<(), WebRtcError> {
        if self.srtp_send.is_some() && self.srtp_recv.is_some() {
            return Ok(());
        }
        let exported = self.dtls.export_srtp_keys()?;
        let (send_key, send_salt, recv_key, recv_salt) = match self.dtls.role() {
            DtlsRole::Client => (
                &exported.client_master_key,
                &exported.client_master_salt,
                &exported.server_master_key,
                &exported.server_master_salt,
            ),
            DtlsRole::Server => (
                &exported.server_master_key,
                &exported.server_master_salt,
                &exported.client_master_key,
                &exported.client_master_salt,
            ),
        };
        self.srtp_send = Some(SrtpSession::new(send_key, send_salt, exported.profile));
        self.srtp_recv = Some(SrtpSession::new(recv_key, recv_salt, exported.profile));
        Ok(())
    }

    /// Protect an outbound RTP packet using the DTLS-derived SRTP session.
    pub fn send_rtp(&mut self, rtp: &RtpPacket) -> Result<Vec<u8>, WebRtcError> {
        let srtp = self
            .srtp_send
            .as_mut()
            .ok_or_else(|| WebRtcError::SrtpError("SRTP send session not initialized".into()))?;
        let raw = rtp.encode()?;
        srtp.protect_rtp(&raw)
    }

    /// Unprotect an inbound SRTP packet into a decoded `RtpPacket`.
    pub fn recv_rtp(&mut self, srtp_bytes: &[u8]) -> Result<RtpPacket, WebRtcError> {
        let srtp = self
            .srtp_recv
            .as_mut()
            .ok_or_else(|| WebRtcError::SrtpError("SRTP recv session not initialized".into()))?;
        let raw = srtp.unprotect_rtp(srtp_bytes)?;
        RtpPacket::decode(&raw)
    }

    /// Protect an outbound RTCP compound packet into SRTCP.
    pub fn send_rtcp(&mut self, packets: &[RtcpPacket]) -> Result<Vec<u8>, WebRtcError> {
        let srtp = self
            .srtp_send
            .as_mut()
            .ok_or_else(|| WebRtcError::SrtpError("SRTP send session not initialized".into()))?;
        let raw = RtcpPacket::encode_compound(packets)?;
        srtp.protect_rtcp(&raw)
    }

    /// Unprotect an inbound SRTCP packet into decoded `RtcpPacket`s.
    pub fn recv_rtcp(&mut self, srtcp_bytes: &[u8]) -> Result<Vec<RtcpPacket>, WebRtcError> {
        let srtp = self
            .srtp_recv
            .as_mut()
            .ok_or_else(|| WebRtcError::SrtpError("SRTP recv session not initialized".into()))?;
        let raw = srtp.unprotect_rtcp(srtcp_bytes)?;
        RtcpPacket::decode_compound(&raw)
    }
}
