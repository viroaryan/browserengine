//! Persistent RFC 9111 HTTP Disk Cache (`DiskResourceCache`) with binary `NHTC` v1 index,
//! CRC-32 integrity checksums, SHA-256 content hashing, Vary-aware variant matching,
//! `304 Not Modified` revalidation, LRU + byte-budget eviction, and `E-08` compiled
//! JS bytecode caching for `priti12`.
//!
//! # On-Disk Layout
//!
//! ```text
//! <cache_root>/
//!   index.nhtc           # Binary NHTC v1 index with header, per-record, and footer CRC-32
//!   entries/
//!     <id_hex>.nhte      # Binary NHTE v1 entry file (Response + optional BytecodeBlob + CRC-32)
//! ```
//!
//! # Integrity & Crash Safety
//!
//! - Every index write and every `.nhte` entry write is staged to a `.tmp` file, flushed,
//!   and atomically renamed into place.
//! - If an entry file fails CRC-32 verification on read or open, it is quarantined/evicted
//!   rather than serving corrupted bytes.
//! - If `index.nhtc` is missing or corrupted, [`DiskResourceCache::rebuild_index_from_entries`]
//!   can reconstruct the index by scanning valid `entries/*.nhte` files.

use crate::response::Response;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Binary magic bytes for the `index.nhtc` file.
pub const INDEX_MAGIC: [u8; 4] = *b"NHTC";

/// Binary magic bytes for individual `.nhte` entry files.
pub const ENTRY_MAGIC: [u8; 4] = *b"NHTE";

/// End-of-index marker bytes.
pub const INDEX_END_MARKER: [u8; 4] = *b"ENDM";

/// Current binary format version for both index and entry files.
pub const FORMAT_VERSION: u16 = 1;

/// Default maximum number of cached entries on disk.
pub const DEFAULT_DISK_MAX_ENTRIES: usize = 4096;

/// Default total body byte budget on disk (256 MiB).
pub const DEFAULT_DISK_MAX_BYTES: usize = 256 * 1024 * 1024;

/// Default maximum single response body size (16 MiB).
pub const DEFAULT_DISK_MAX_ENTRY_BYTES: usize = 16 * 1024 * 1024;

/// Default total bytecode cache budget on disk (64 MiB).
pub const DEFAULT_DISK_MAX_BYTECODE_BYTES: usize = 64 * 1024 * 1024;

/// Default maximum in-memory hot cache entries (L1 tier).
pub const DEFAULT_HOT_CACHE_ENTRIES: usize = 128;

/// Default maximum freshness lifetime cap (1 day in seconds).
pub const DEFAULT_MAX_TTL_SECS: i64 = 86_400;

/// Default heuristic freshness lifetime for static subresources (5 minutes).
pub const DEFAULT_SUBRESOURCE_TTL_SECS: i64 = 300;

/// Index header fixed size in bytes.
/// magic(4) + version(2) + flags(2) + entry_count(4) + total_body_bytes(8)
/// + total_bytecode_bytes(8) + tick(8) + created_at(8) + last_compacted_at(8) + header_crc32(4) = 56
const INDEX_HEADER_SIZE: usize = 56;

/// Index footer fixed size in bytes: payload_crc32(4) + end_marker(4) = 8.
const INDEX_FOOTER_SIZE: usize = 8;

// ============================================================================
// Errors & Configuration
// ============================================================================

/// Errors returned by [`DiskResourceCache`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskCacheError {
    /// Underlying filesystem I/O error.
    Io(String),
    /// Binary format magic, version, or framing is invalid.
    CorruptFormat(String),
    /// CRC-32 checksum mismatch detected.
    ChecksumMismatch {
        context: String,
        expected: u32,
        actual: u32,
    },
    /// Cache entry exceeded configured size limits.
    EntryTooLarge { size: usize, limit: usize },
    /// Invalid cache directory or path.
    InvalidPath(String),
}

impl fmt::Display for DiskCacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "Disk cache I/O error: {msg}"),
            Self::CorruptFormat(msg) => write!(f, "Disk cache corrupt format: {msg}"),
            Self::ChecksumMismatch {
                context,
                expected,
                actual,
            } => write!(
                f,
                "Disk cache CRC-32 mismatch in {context}: expected 0x{expected:08x}, got 0x{actual:08x}"
            ),
            Self::EntryTooLarge { size, limit } => {
                write!(f, "Disk cache entry size {size} exceeds limit {limit}")
            }
            Self::InvalidPath(msg) => write!(f, "Disk cache invalid path: {msg}"),
        }
    }
}

impl std::error::Error for DiskCacheError {}

impl From<std::io::Error> for DiskCacheError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// Configuration for [`DiskResourceCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskCacheConfig {
    /// Maximum number of entries in the cache index.
    pub max_entries: usize,
    /// Maximum total response body bytes stored across all entries.
    pub max_bytes: usize,
    /// Maximum size of a single response body in bytes.
    pub max_entry_bytes: usize,
    /// Maximum total compiled bytecode bytes stored across all entries.
    pub max_bytecode_bytes: usize,
    /// Maximum number of entries kept in the L1 in-memory hot tier.
    pub hot_cache_entries: usize,
    /// Upper bound on freshness lifetime in seconds.
    pub max_ttl_secs: i64,
    /// Heuristic TTL in seconds for static subresources without explicit freshness headers.
    pub default_subresource_ttl_secs: i64,
    /// Verify entry file CRC-32 on every disk read.
    pub verify_crc_on_read: bool,
    /// Verify all `.nhte` entry files exist and match CRC-32 when opening the cache.
    pub verify_entries_on_open: bool,
    /// Call `sync_all()` on files before atomic rename.
    pub sync_on_write: bool,
    /// Flush `index.nhtc` to disk immediately on every mutation.
    pub flush_index_on_write: bool,
    /// Attempt to rebuild the index from `entries/*.nhte` if `index.nhtc` is corrupt.
    pub auto_rebuild_on_corrupt_index: bool,
}

impl Default for DiskCacheConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_DISK_MAX_ENTRIES,
            max_bytes: DEFAULT_DISK_MAX_BYTES,
            max_entry_bytes: DEFAULT_DISK_MAX_ENTRY_BYTES,
            max_bytecode_bytes: DEFAULT_DISK_MAX_BYTECODE_BYTES,
            hot_cache_entries: DEFAULT_HOT_CACHE_ENTRIES,
            max_ttl_secs: DEFAULT_MAX_TTL_SECS,
            default_subresource_ttl_secs: DEFAULT_SUBRESOURCE_TTL_SECS,
            verify_crc_on_read: true,
            verify_entries_on_open: false,
            sync_on_write: false,
            flush_index_on_write: true,
            auto_rebuild_on_corrupt_index: true,
        }
    }
}

/// Telemetry counters for [`DiskResourceCache`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiskCacheStats {
    /// Fresh cache hits (0 network bytes needed).
    pub hits: u64,
    /// L1 in-memory hot cache hits (0 disk reads needed).
    pub hot_hits: u64,
    /// Stale cache hits that require conditional revalidation.
    pub stale_hits: u64,
    /// Cache misses.
    pub misses: u64,
    /// Successful `304 Not Modified` revalidations.
    pub revalidations_304: u64,
    /// Responses stored to disk.
    pub stores: u64,
    /// Responses rejected because of `no-store`, `Vary: *`, non-cacheable status, or size.
    pub store_rejections: u64,
    /// Entries evicted due to entry count or byte budget.
    pub evictions: u64,
    /// CRC-32 integrity errors detected.
    pub crc_errors: u64,
    /// Compiled JS bytecode hits (`E-08`).
    pub bytecode_hits: u64,
    /// Compiled JS bytecode misses.
    pub bytecode_misses: u64,
    /// Bytecode invalidations due to script content hash mismatch.
    pub bytecode_invalidations: u64,
    /// Total `.nhte` file reads from disk.
    pub disk_reads: u64,
    /// Total `.nhte` file writes to disk.
    pub disk_writes: u64,
    /// Total `index.nhtc` flushes to disk.
    pub index_flushes: u64,
    /// Current number of entries in the index.
    pub total_entries: usize,
    /// Current total body bytes across all indexed entries.
    pub total_body_bytes: usize,
    /// Current total bytecode bytes across all indexed entries.
    pub total_bytecode_bytes: usize,
}

/// Outcome of calling [`DiskResourceCache::store`] or [`DiskResourceCache::store_at`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreOutcome {
    /// Entry was written to disk and indexed.
    Stored {
        entry_id: u64,
        expires_at: i64,
        content_hash: ContentHash,
        evicted_count: usize,
    },
    /// Response was not cacheable per RFC 9111 or exceeded entry size limits.
    NotStored(StoreRejectionReason),
}

/// Reason a response was not stored in the disk cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreRejectionReason {
    /// `Cache-Control: no-store` present.
    NoStore,
    /// `Vary: *` present.
    VaryStar,
    /// `no-cache` or `max-age=0` without `ETag` or `Last-Modified` validator.
    NoValidatorForRevalidateOnly,
    /// Document-like response without explicit lifetime or validator.
    UncacheableDocumentWithoutValidator,
    /// HTTP status code is not cacheable per RFC 9111.
    UncacheableStatus(u16),
    /// Body exceeds `max_entry_bytes` or `max_bytes`.
    BodyTooLarge,
}

/// Result of looking up a URL + request headers in [`DiskResourceCache`].
#[derive(Debug, Clone)]
pub enum DiskLookup {
    /// A fresh response that can be served immediately without any network request.
    Fresh(CachedHit),
    /// An expired response that can be revalidated with conditional request headers.
    Stale {
        /// Value for `If-None-Match`.
        if_none_match: Option<String>,
        /// Value for `If-Modified-Since`.
        if_modified_since: Option<String>,
        /// True if `stale-while-revalidate` window is currently active.
        stale_while_revalidate: bool,
        /// True if `stale-if-error` window is currently active.
        stale_if_error: bool,
        /// The stale cached response (usable when `stale_while_revalidate` or `stale_if_error` applies).
        stale_response: Response,
        /// Associated compiled bytecode if present and matching `content_hash`.
        bytecode: Option<BytecodeBlob>,
    },
    /// No usable entry found (or corrupted entry was quarantined).
    Miss,
}

/// A fresh cache hit returned by [`DiskResourceCache::lookup`].
#[derive(Debug, Clone)]
pub struct CachedHit {
    /// Reconstructed HTTP response.
    pub response: Response,
    /// SHA-256 hash of `response.body`.
    pub content_hash: ContentHash,
    /// Optional compiled JS bytecode (`E-08`) associated with this script.
    pub bytecode: Option<BytecodeBlob>,
    /// Current age of the cached response in seconds.
    pub age_secs: i64,
    /// Remaining freshness lifetime in seconds.
    pub ttl_remaining_secs: i64,
    /// Entry ID on disk.
    pub entry_id: u64,
}

/// Compiled JS bytecode hit returned by [`DiskResourceCache::lookup_bytecode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BytecodeHit {
    /// Script URL.
    pub script_url: String,
    /// SHA-256 content hash of the script source bytes.
    pub content_hash: ContentHash,
    /// Bytecode format version (e.g. `priti12` VM ISA version).
    pub bytecode_version: u32,
    /// Compiled bytecode payload.
    pub bytecode: Vec<u8>,
    /// Unix timestamp when bytecode was stored.
    pub compiled_at: i64,
}

/// Summary of an indexed cache entry for inspection/debugging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntrySummary {
    pub entry_id: u64,
    pub url: String,
    pub vary_key: String,
    pub status: u16,
    pub expires_at: i64,
    pub stored_at: i64,
    pub body_len: usize,
    pub bytecode_len: usize,
    pub content_hash: ContentHash,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub hit_count: u64,
}

/// Report returned by [`DiskResourceCache::compact`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompactionReport {
    pub orphan_files_removed: usize,
    pub missing_entries_pruned: usize,
    pub corrupt_entries_pruned: usize,
    pub bytes_reclaimed: usize,
}

/// Report returned by [`DiskResourceCache::rebuild_index_from_entries`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RebuildReport {
    pub files_scanned: usize,
    pub entries_recovered: usize,
    pub corrupt_files_skipped: usize,
}

/// Report returned by [`DiskResourceCache::verify_integrity`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IntegrityReport {
    pub total_indexed: usize,
    pub valid_entries: usize,
    pub missing_files: Vec<u64>,
    pub corrupt_entries: Vec<u64>,
    pub orphan_files: Vec<String>,
}

// ============================================================================
// CRC-32 (IEEE 802.3)
// ============================================================================

/// Precomputed IEEE 802.3 CRC-32 lookup table (`0xEDB88320` reflected polynomial).
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0usize;
        while k < 8 {
            if (c & 1) != 0 {
                c = 0xEDB8_8320 ^ (c >> 1);
            } else {
                c >>= 1;
            }
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

/// Incremental IEEE 802.3 CRC-32 hasher.
#[derive(Debug, Clone, Copy)]
pub struct Crc32 {
    state: u32,
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    /// Creates a new CRC-32 hasher.
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    /// Feeds `bytes` into the CRC-32 state.
    pub fn update(&mut self, bytes: &[u8]) {
        let mut crc = self.state;
        for &b in bytes {
            let idx = ((crc ^ (b as u32)) & 0xFF) as usize;
            crc = CRC32_TABLE[idx] ^ (crc >> 8);
        }
        self.state = crc;
    }

    /// Finalizes and returns the 32-bit CRC-32 checksum.
    pub const fn finalize(self) -> u32 {
        self.state ^ 0xFFFF_FFFF
    }

    /// Computes the CRC-32 checksum of a single byte slice.
    pub fn checksum(bytes: &[u8]) -> u32 {
        let mut hasher = Self::new();
        hasher.update(bytes);
        hasher.finalize()
    }
}

// ============================================================================
// SHA-256 Content Hashing (FIPS 180-4, Pure Safe Rust)
// ============================================================================

/// 256-bit SHA-256 content hash used for response bodies and `E-08` bytecode keys.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContentHash(pub [u8; 32]);

impl ContentHash {
    /// Zero-initialized placeholder hash.
    pub const ZERO: Self = Self([0u8; 32]);

    /// Computes the SHA-256 hash of `data`.
    pub fn of(data: &[u8]) -> Self {
        Self(sha256(data))
    }

    /// Returns the raw 32-byte digest.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Formats the digest as lowercase 64-character hexadecimal.
    pub fn to_hex(&self) -> String {
        let mut out = String::with_capacity(64);
        for &b in &self.0 {
            out.push(HEX_DIGITS[(b >> 4) as usize]);
            out.push(HEX_DIGITS[(b & 0x0F) as usize]);
        }
        out
    }

    /// Parses a 64-character hex string into a [`ContentHash`].
    pub fn from_hex(hex: &str) -> Option<Self> {
        if hex.len() != 64 {
            return None;
        }
        let bytes = hex.as_bytes();
        let mut out = [0u8; 32];
        for i in 0..32 {
            let hi = hex_val(bytes[i * 2])?;
            let lo = hex_val(bytes[i * 2 + 1])?;
            out[i] = (hi << 4) | lo;
        }
        Some(Self(out))
    }
}

impl fmt::Debug for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ContentHash({})", self.to_hex())
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

const HEX_DIGITS: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
];

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

const SHA256_K: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5,
    0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174,
    0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da,
    0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7, 0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967,
    0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85,
    0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070,
    0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2,
];

/// Computes the FIPS 180-4 SHA-256 digest of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let (blocks, rem) = data.as_chunks::<64>();
    for block in blocks {
        sha256_compress(&mut state, block);
    }

    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;

    let total_tail_len = if rem.len() < 56 { 64 } else { 128 };
    tail[total_tail_len - 8..total_tail_len].copy_from_slice(&bit_len.to_be_bytes());

    sha256_compress(&mut state, &tail[..64]);
    if total_tail_len == 128 {
        sha256_compress(&mut state, &tail[64..128]);
    }

    let mut digest = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

fn sha256_compress(state: &mut [u32; 8], block: &[u8]) {
    let mut w = [0u32; 64];
    for (i, slot) in w.iter_mut().enumerate().take(16) {
        let j = i * 4;
        *slot = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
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

// ============================================================================
// Binary Reader / Writer Primitives
// ============================================================================

struct BinaryWriter {
    buf: Vec<u8>,
}

impl BinaryWriter {
    fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    fn write_bytes_raw(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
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

    fn write_i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_str(&mut self, s: &str) {
        let bytes = s.as_bytes();
        self.write_u32(bytes.len() as u32);
        self.buf.extend_from_slice(bytes);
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

    fn write_len_bytes(&mut self, bytes: &[u8]) {
        self.write_u64(bytes.len() as u64);
        self.buf.extend_from_slice(bytes);
    }

    fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    fn into_vec(self) -> Vec<u8> {
        self.buf
    }
}

struct BinaryReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinaryReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn position(&self) -> usize {
        self.pos
    }

    fn read_exact(&mut self, len: usize) -> Result<&'a [u8], DiskCacheError> {
        if self.remaining() < len {
            return Err(DiskCacheError::CorruptFormat(format!(
                "unexpected EOF at offset {} (needed {} bytes, {} remaining)",
                self.pos,
                len,
                self.remaining()
            )));
        }
        let slice = &self.data[self.pos..self.pos + len];
        self.pos += len;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, DiskCacheError> {
        let b = self.read_exact(1)?;
        Ok(b[0])
    }

    fn read_u16(&mut self) -> Result<u16, DiskCacheError> {
        let b = self.read_exact(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, DiskCacheError> {
        let b = self.read_exact(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, DiskCacheError> {
        let b = self.read_exact(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_i64(&mut self) -> Result<i64, DiskCacheError> {
        let b = self.read_exact(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_hash(&mut self) -> Result<ContentHash, DiskCacheError> {
        let b = self.read_exact(32)?;
        let mut arr = [0u8; 32];
        arr.copy_from_slice(b);
        Ok(ContentHash(arr))
    }

    fn read_str(&mut self) -> Result<String, DiskCacheError> {
        let len = self.read_u32()? as usize;
        if len > 16 * 1024 * 1024 {
            return Err(DiskCacheError::CorruptFormat(format!(
                "string length {len} exceeds 16 MiB sanity limit"
            )));
        }
        let bytes = self.read_exact(len)?;
        String::from_utf8(bytes.to_vec())
            .map_err(|e| DiskCacheError::CorruptFormat(format!("invalid UTF-8 string: {e}")))
    }

    fn read_opt_str(&mut self) -> Result<Option<String>, DiskCacheError> {
        let present = self.read_u8()?;
        match present {
            0 => Ok(None),
            1 => Ok(Some(self.read_str()?)),
            other => Err(DiskCacheError::CorruptFormat(format!(
                "invalid optional flag byte: {other}"
            ))),
        }
    }

    fn read_len_bytes(&mut self, max_len: usize) -> Result<Vec<u8>, DiskCacheError> {
        let len_u64 = self.read_u64()?;
        let len = usize::try_from(len_u64).map_err(|_| {
            DiskCacheError::CorruptFormat(format!("byte length {len_u64} overflows usize"))
        })?;
        if len > max_len {
            return Err(DiskCacheError::CorruptFormat(format!(
                "byte payload length {len} exceeds limit {max_len}"
            )));
        }
        let slice = self.read_exact(len)?;
        Ok(slice.to_vec())
    }
}

// ============================================================================
// RFC 9110 HTTP Date Parser & Formatter
// ============================================================================

/// Parses HTTP-date formats (IMF-fixdate, RFC 850, and asctime) into Unix seconds.
pub fn parse_http_date(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }

    // 1. IMF-fixdate: "Sun, 06 Nov 1994 08:49:37 GMT"
    // 2. RFC 850:     "Sunday, 06-Nov-94 08:49:37 GMT"
    // 3. asctime:     "Sun Nov  6 08:49:37 1994"
    if let Some((_, rest)) = s.split_once(',') {
        let tokens: Vec<&str> = rest.split_whitespace().collect();
        if tokens.len() < 3 {
            return None;
        }
        if tokens[0].contains('-') {
            // RFC 850: 06-Nov-94 08:49:37 GMT
            let parts: Vec<&str> = tokens[0].split('-').collect();
            if parts.len() != 3 {
                return None;
            }
            let day: i64 = parts[0].parse().ok()?;
            let month = parse_month(parts[1])?;
            let yy: i64 = parts[2].parse().ok()?;
            let year = if yy >= 70 { 1900 + yy } else { 2000 + yy };
            let (hour, min, sec) = parse_hms(tokens[1])?;
            return ymd_hms_to_unix(year, month, day, hour, min, sec);
        } else {
            // IMF-fixdate: 06 Nov 1994 08:49:37 GMT
            if tokens.len() < 4 {
                return None;
            }
            let day: i64 = tokens[0].parse().ok()?;
            let month = parse_month(tokens[1])?;
            let year: i64 = tokens[2].parse().ok()?;
            let (hour, min, sec) = parse_hms(tokens[3])?;
            return ymd_hms_to_unix(year, month, day, hour, min, sec);
        }
    }

    // asctime: "Sun Nov  6 08:49:37 1994"
    let tokens: Vec<&str> = s.split_whitespace().collect();
    if tokens.len() == 5 {
        let month = parse_month(tokens[1])?;
        let day: i64 = tokens[2].parse().ok()?;
        let (hour, min, sec) = parse_hms(tokens[3])?;
        let year: i64 = tokens[4].parse().ok()?;
        return ymd_hms_to_unix(year, month, day, hour, min, sec);
    }

    None
}

/// Formats a Unix timestamp in seconds as an RFC 9110 IMF-fixdate string.
pub fn format_http_date(unix_secs: i64) -> String {
    let days_since_epoch = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let min = (secs_of_day % 3600) / 60;
    let sec = secs_of_day % 60;

    // 1970-01-01 was Thursday (index 4 where 0=Sun..6=Sat).
    let wday = (days_since_epoch + 4).rem_euclid(7) as usize;
    let (year, month, day) = civil_from_days(days_since_epoch);

    const WDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let m_name = MONTHS[(month - 1).clamp(0, 11) as usize];
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        WDAYS[wday], day, m_name, year, hour, min, sec
    )
}

fn parse_month(m: &str) -> Option<i64> {
    match m.to_ascii_lowercase().as_str() {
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

fn parse_hms(hms: &str) -> Option<(i64, i64, i64)> {
    let mut parts = hms.split(':');
    let h: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let s: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    if !(0..=23).contains(&h) || !(0..=59).contains(&m) || !(0..=60).contains(&s) {
        return None;
    }
    Some((h, m, s))
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn ymd_hms_to_unix(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    min: i64,
    sec: i64,
) -> Option<i64> {
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let dim = days_in_month(year, month);
    if day < 1 || day > dim {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + min * 60 + sec)
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's days-to-civil algorithm.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m, d)
}

// ============================================================================
// RFC 9111 Cache-Control & Vary Helpers
// ============================================================================

/// Parsed RFC 9111 `Cache-Control` directives (response or request).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheControl {
    pub max_age: Option<i64>,
    pub s_maxage: Option<i64>,
    pub no_cache: bool,
    pub no_store: bool,
    pub must_revalidate: bool,
    pub proxy_revalidate: bool,
    pub public: bool,
    pub private: bool,
    pub immutable: bool,
    pub stale_while_revalidate: Option<i64>,
    pub stale_if_error: Option<i64>,
    pub min_fresh: Option<i64>,
    pub max_stale: Option<Option<i64>>,
    pub only_if_cached: bool,
}

impl CacheControl {
    /// Parses a `Cache-Control` header value (or comma-joined multiple headers).
    pub fn parse(header_value: &str) -> Self {
        let mut cc = Self::default();
        for part in split_directives(header_value) {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (raw_key, raw_val) = match trimmed.split_once('=') {
                Some((k, v)) => (k.trim(), Some(v.trim().trim_matches('"'))),
                None => (trimmed, None),
            };
            match raw_key.to_ascii_lowercase().as_str() {
                "max-age" => {
                    if let Some(v) = raw_val.and_then(|s| s.parse::<i64>().ok()) {
                        cc.max_age = Some(v.max(0));
                    }
                }
                "s-maxage" => {
                    if let Some(v) = raw_val.and_then(|s| s.parse::<i64>().ok()) {
                        cc.s_maxage = Some(v.max(0));
                    }
                }
                "no-cache" => cc.no_cache = true,
                "no-store" => cc.no_store = true,
                "must-revalidate" => cc.must_revalidate = true,
                "proxy-revalidate" => cc.proxy_revalidate = true,
                "public" => cc.public = true,
                "private" => cc.private = true,
                "immutable" => cc.immutable = true,
                "stale-while-revalidate" => {
                    if let Some(v) = raw_val.and_then(|s| s.parse::<i64>().ok()) {
                        cc.stale_while_revalidate = Some(v.max(0));
                    }
                }
                "stale-if-error" => {
                    if let Some(v) = raw_val.and_then(|s| s.parse::<i64>().ok()) {
                        cc.stale_if_error = Some(v.max(0));
                    }
                }
                "min-fresh" => {
                    if let Some(v) = raw_val.and_then(|s| s.parse::<i64>().ok()) {
                        cc.min_fresh = Some(v.max(0));
                    }
                }
                "max-stale" => {
                    let parsed = raw_val.and_then(|s| s.parse::<i64>().ok()).map(|v| v.max(0));
                    cc.max_stale = Some(parsed);
                }
                "only-if-cached" => cc.only_if_cached = true,
                _ => {}
            }
        }
        cc
    }
}

/// Splits a `Cache-Control` header on commas outside of quoted strings.
fn split_directives(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                out.push(&input[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start <= input.len() {
        out.push(&input[start..]);
    }
    out
}

/// Extracts a case-insensitive header value from a [`Response`].
fn response_header<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
    let lower = name.to_ascii_lowercase();
    if let Some(v) = response.headers.get(&lower) {
        return Some(v.as_str());
    }
    response
        .raw_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Computes a combined `CacheControl` across all `cache-control` headers in `response`.
fn parse_response_cache_control(response: &Response) -> CacheControl {
    let all = response.get_all_headers("cache-control");
    if !all.is_empty() {
        let joined = all.join(", ");
        return CacheControl::parse(&joined);
    }
    if let Some(cc) = response_header(response, "cache-control") {
        return CacheControl::parse(cc);
    }
    CacheControl::default()
}

/// Parses `Vary` header field names in canonical sorted order.
/// Returns `None` if `Vary: *` is present (never cacheable).
pub fn parse_vary_fields(vary_header: Option<&str>) -> Option<Vec<String>> {
    let Some(raw) = vary_header else {
        return Some(Vec::new());
    };
    let mut fields = Vec::new();
    for part in raw.split(',') {
        let f = part.trim().to_ascii_lowercase();
        if f.is_empty() {
            continue;
        }
        if f == "*" {
            return None;
        }
        if !fields.contains(&f) {
            fields.push(f);
        }
    }
    fields.sort();
    Some(fields)
}

/// Computes the canonical `vary_key` string for a given `Vary` header and request headers.
pub fn compute_vary_key(vary_header: Option<&str>, request_headers: &[(&str, &str)]) -> Option<String> {
    let fields = parse_vary_fields(vary_header)?;
    if fields.is_empty() {
        return Some(String::new());
    }
    let mut parts = Vec::with_capacity(fields.len());
    for field in fields {
        let mut vals: Vec<&str> = request_headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(&field))
            .map(|(_, v)| v.trim())
            .collect();
        vals.sort_unstable();
        parts.push(format!("{}={}", field, vals.join(",")));
    }
    Some(parts.join(";"))
}

/// Builds the full cache lookup key from URL and canonical `vary_key`.
fn make_cache_key(url: &str, vary_key: &str) -> String {
    if vary_key.is_empty() {
        url.to_string()
    } else {
        format!("{url}\x1f{vary_key}")
    }
}

fn status_is_cacheable(status: u16) -> bool {
    matches!(
        status,
        200 | 203 | 204 | 300 | 301 | 308 | 404 | 405 | 410 | 414 | 501
    )
}

fn status_is_heuristically_cacheable(status: u16) -> bool {
    matches!(status, 200 | 203 | 204 | 300 | 301 | 308 | 410)
}

fn is_document_like(response: &Response) -> bool {
    let mime = response
        .mime_type
        .as_deref()
        .or_else(|| response_header(response, "content-type"))
        .unwrap_or("")
        .to_ascii_lowercase();
    mime.starts_with("text/html")
        || mime.starts_with("application/xhtml")
        || mime.contains("json")
        || mime.starts_with("text/plain")
}

fn has_validator(response: &Response) -> bool {
    response_header(response, "etag").is_some()
        || response_header(response, "last-modified").is_some()
}

/// Evaluates RFC 9111 cacheability and freshness lifetime in seconds.
/// Returns `Ok(ttl_secs)` where `0` means "store, but revalidate on every use",
/// or `Err(StoreRejectionReason)` when the response must not be stored.
fn evaluate_freshness(
    response: &Response,
    now_secs: i64,
    config: &DiskCacheConfig,
) -> Result<i64, StoreRejectionReason> {
    if !status_is_cacheable(response.status) {
        return Err(StoreRejectionReason::UncacheableStatus(response.status));
    }

    let cc = parse_response_cache_control(response);
    if cc.no_store {
        return Err(StoreRejectionReason::NoStore);
    }

    if let Some(vary) = response_header(response, "vary")
        && parse_vary_fields(Some(vary)).is_none()
    {
        return Err(StoreRejectionReason::VaryStar);
    }

    let has_val = has_validator(response);

    if cc.no_cache || cc.max_age == Some(0) {
        return if has_val {
            Ok(0)
        } else {
            Err(StoreRejectionReason::NoValidatorForRevalidateOnly)
        };
    }

    if let Some(max_age) = cc.max_age {
        let initial_age = response_header(response, "age")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0)
            .max(0);
        let remaining = (max_age - initial_age).max(0);
        return Ok(remaining.min(config.max_ttl_secs));
    }

    if let Some(expires_str) = response_header(response, "expires") {
        if let Some(expires_ts) = parse_http_date(expires_str) {
            let date_ts = response_header(response, "date")
                .and_then(parse_http_date)
                .unwrap_or(now_secs);
            let ttl = (expires_ts - date_ts).clamp(0, config.max_ttl_secs);
            if ttl == 0 && !has_val {
                return Err(StoreRejectionReason::NoValidatorForRevalidateOnly);
            }
            return Ok(ttl);
        }
        // Invalid Expires (e.g., "0" or "-1") means already expired per RFC 9111 §5.3.
        return if has_val {
            Ok(0)
        } else {
            Err(StoreRejectionReason::NoValidatorForRevalidateOnly)
        };
    }

    if !status_is_heuristically_cacheable(response.status) {
        return Err(StoreRejectionReason::UncacheableStatus(response.status));
    }

    if is_document_like(response) {
        return if has_val {
            Ok(0)
        } else {
            Err(StoreRejectionReason::UncacheableDocumentWithoutValidator)
        };
    }

    if let Some(lm_str) = response_header(response, "last-modified")
        && let Some(lm_ts) = parse_http_date(lm_str)
    {
        let date_ts = response_header(response, "date")
            .and_then(parse_http_date)
            .unwrap_or(now_secs);
        let age = (date_ts - lm_ts).max(0);
        let heuristic = (age / 10).clamp(0, config.max_ttl_secs);
        if heuristic > 0 {
            return Ok(heuristic);
        }
    }

    Ok(config.default_subresource_ttl_secs.min(config.max_ttl_secs))
}

// ============================================================================
// Binary Format Structures (NHTC v1 Index & NHTE v1 Entry)
// ============================================================================

/// Compiled JavaScript bytecode blob (`E-08`) stored alongside a cached script response
/// so `priti12` can skip re-parsing on repeat loads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BytecodeBlob {
    /// Bytecode ISA/format version.
    pub bytecode_version: u32,
    /// Canonical script URL.
    pub script_url: String,
    /// SHA-256 hash of the script source bytes that produced this bytecode.
    pub source_hash: ContentHash,
    /// Unix timestamp when this bytecode was compiled/stored.
    pub compiled_at: i64,
    /// Raw compiled bytecode bytes.
    pub bytes: Vec<u8>,
}

impl BytecodeBlob {
    fn write_to(&self, w: &mut BinaryWriter) {
        w.write_u32(self.bytecode_version);
        w.write_str(&self.script_url);
        w.write_bytes_raw(self.source_hash.as_bytes());
        w.write_i64(self.compiled_at);
        w.write_len_bytes(&self.bytes);
    }

    fn read_from(r: &mut BinaryReader<'_>, max_bytes: usize) -> Result<Self, DiskCacheError> {
        let bytecode_version = r.read_u32()?;
        let script_url = r.read_str()?;
        let source_hash = r.read_hash()?;
        let compiled_at = r.read_i64()?;
        let bytes = r.read_len_bytes(max_bytes)?;
        Ok(Self {
            bytecode_version,
            script_url,
            source_hash,
            compiled_at,
            bytes,
        })
    }
}

/// Complete serialized `.nhte` entry payload on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DiskEntryFile {
    entry_id: u64,
    url: String,
    vary_key: String,
    response: Response,
    content_hash: ContentHash,
    expires_at: i64,
    stored_at: i64,
    bytecode: Option<BytecodeBlob>,
}

impl DiskEntryFile {
    /// Serializes the entry to a binary `NHTE` v1 buffer with trailing IEEE CRC-32.
    fn encode(&self) -> Vec<u8> {
        let approx_cap = 256
            + self.url.len()
            + self.response.body.len()
            + self.bytecode.as_ref().map_or(0, |b| b.bytes.len() + 64);
        let mut w = BinaryWriter::with_capacity(approx_cap);

        w.write_bytes_raw(&ENTRY_MAGIC);
        w.write_u16(FORMAT_VERSION);
        let flags: u16 = if self.bytecode.is_some() { 1 } else { 0 };
        w.write_u16(flags);
        w.write_u64(self.entry_id);
        w.write_str(&self.url);
        w.write_str(&self.vary_key);
        w.write_i64(self.expires_at);
        w.write_i64(self.stored_at);
        w.write_bytes_raw(self.content_hash.as_bytes());

        // Response fields
        w.write_u16(self.response.status);
        w.write_opt_str(self.response.mime_type.as_deref());
        w.write_opt_str(self.response.final_url.as_deref());

        // Deterministic header ordering
        let mut sorted_headers: Vec<(&String, &String)> = self.response.headers.iter().collect();
        sorted_headers.sort_by(|a, b| a.0.cmp(b.0));
        w.write_u32(sorted_headers.len() as u32);
        for (k, v) in sorted_headers {
            w.write_str(k);
            w.write_str(v);
        }

        w.write_u32(self.response.raw_headers.len() as u32);
        for (k, v) in &self.response.raw_headers {
            w.write_str(k);
            w.write_str(v);
        }

        w.write_len_bytes(&self.response.body);

        match &self.bytecode {
            Some(blob) => {
                w.write_u8(1);
                blob.write_to(&mut w);
            }
            None => {
                w.write_u8(0);
            }
        }

        let crc = Crc32::checksum(w.as_slice());
        w.write_u32(crc);
        w.into_vec()
    }

    /// Decodes a binary `NHTE` v1 buffer, optionally verifying the trailing CRC-32.
    fn decode(
        data: &[u8],
        verify_crc: bool,
        max_body_bytes: usize,
        max_bytecode_bytes: usize,
    ) -> Result<(Self, u32), DiskCacheError> {
        // Minimum header + trailing CRC-32
        if data.len() < 12 {
            return Err(DiskCacheError::CorruptFormat(
                "entry file shorter than 12 bytes".to_string(),
            ));
        }

        let payload_len = data.len() - 4;
        let stored_crc = u32::from_le_bytes([
            data[payload_len],
            data[payload_len + 1],
            data[payload_len + 2],
            data[payload_len + 3],
        ]);

        if verify_crc {
            let computed_crc = Crc32::checksum(&data[..payload_len]);
            if computed_crc != stored_crc {
                return Err(DiskCacheError::ChecksumMismatch {
                    context: "entry file".to_string(),
                    expected: stored_crc,
                    actual: computed_crc,
                });
            }
        }

        let mut r = BinaryReader::new(&data[..payload_len]);
        let magic = r.read_exact(4)?;
        if magic != ENTRY_MAGIC {
            return Err(DiskCacheError::CorruptFormat(format!(
                "invalid entry magic: {magic:?}"
            )));
        }
        let version = r.read_u16()?;
        if version != FORMAT_VERSION {
            return Err(DiskCacheError::CorruptFormat(format!(
                "unsupported entry version: {version}"
            )));
        }
        let _flags = r.read_u16()?;
        let entry_id = r.read_u64()?;
        let url = r.read_str()?;
        let vary_key = r.read_str()?;
        let expires_at = r.read_i64()?;
        let stored_at = r.read_i64()?;
        let content_hash = r.read_hash()?;

        let status = r.read_u16()?;
        let mime_type = r.read_opt_str()?;
        let final_url = r.read_opt_str()?;

        let header_count = r.read_u32()? as usize;
        if header_count > 4096 {
            return Err(DiskCacheError::CorruptFormat(format!(
                "header count {header_count} exceeds limit"
            )));
        }
        let mut headers = HashMap::with_capacity(header_count);
        for _ in 0..header_count {
            let k = r.read_str()?;
            let v = r.read_str()?;
            headers.insert(k, v);
        }

        let raw_count = r.read_u32()? as usize;
        if raw_count > 8192 {
            return Err(DiskCacheError::CorruptFormat(format!(
                "raw header count {raw_count} exceeds limit"
            )));
        }
        let mut raw_headers = Vec::with_capacity(raw_count);
        for _ in 0..raw_count {
            let k = r.read_str()?;
            let v = r.read_str()?;
            raw_headers.push((k, v));
        }

        let body = r.read_len_bytes(max_body_bytes.max(1))?;

        let has_bytecode = r.read_u8()?;
        let bytecode = match has_bytecode {
            0 => None,
            1 => Some(BytecodeBlob::read_from(&mut r, max_bytecode_bytes.max(1))?),
            other => {
                return Err(DiskCacheError::CorruptFormat(format!(
                    "invalid bytecode flag: {other}"
                )));
            }
        };

        if r.remaining() != 0 {
            return Err(DiskCacheError::CorruptFormat(format!(
                "trailing {} unparsed bytes in entry file",
                r.remaining()
            )));
        }

        let response = Response {
            status,
            headers,
            raw_headers,
            body,
            mime_type,
            final_url,
        };

        Ok((
            Self {
                entry_id,
                url,
                vary_key,
                response,
                content_hash,
                expires_at,
                stored_at,
                bytecode,
            },
            stored_crc,
        ))
    }
}

/// Metadata record stored inside the binary `index.nhtc` file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexEntryRecord {
    cache_key: String,
    url: String,
    vary_key: String,
    entry_id: u64,
    status: u16,
    expires_at: i64,
    stored_at: i64,
    last_used_tick: u64,
    last_accessed_unix: i64,
    hit_count: u64,
    body_len: usize,
    bytecode_len: usize,
    content_hash: ContentHash,
    etag: Option<String>,
    last_modified: Option<String>,
    vary_header: Option<String>,
    stale_while_revalidate_until: i64,
    stale_if_error_until: i64,
    entry_crc32: u32,
}

impl IndexEntryRecord {
    fn has_validator(&self) -> bool {
        self.etag.is_some() || self.last_modified.is_some()
    }

    fn encode_into(&self, w: &mut BinaryWriter) {
        let start = w.as_slice().len();
        w.write_str(&self.cache_key);
        w.write_str(&self.url);
        w.write_str(&self.vary_key);
        w.write_u64(self.entry_id);
        w.write_u16(self.status);
        w.write_i64(self.expires_at);
        w.write_i64(self.stored_at);
        w.write_u64(self.last_used_tick);
        w.write_i64(self.last_accessed_unix);
        w.write_u64(self.hit_count);
        w.write_u64(self.body_len as u64);
        w.write_u64(self.bytecode_len as u64);
        w.write_bytes_raw(self.content_hash.as_bytes());
        w.write_opt_str(self.etag.as_deref());
        w.write_opt_str(self.last_modified.as_deref());
        w.write_opt_str(self.vary_header.as_deref());
        w.write_i64(self.stale_while_revalidate_until);
        w.write_i64(self.stale_if_error_until);
        w.write_u32(self.entry_crc32);

        let record_crc = Crc32::checksum(&w.as_slice()[start..]);
        w.write_u32(record_crc);
    }

    fn decode_from(r: &mut BinaryReader<'_>) -> Result<Self, DiskCacheError> {
        let start = r.position();
        let cache_key = r.read_str()?;
        let url = r.read_str()?;
        let vary_key = r.read_str()?;
        let entry_id = r.read_u64()?;
        let status = r.read_u16()?;
        let expires_at = r.read_i64()?;
        let stored_at = r.read_i64()?;
        let last_used_tick = r.read_u64()?;
        let last_accessed_unix = r.read_i64()?;
        let hit_count = r.read_u64()?;
        let body_len = usize::try_from(r.read_u64()?)
            .map_err(|_| DiskCacheError::CorruptFormat("body_len overflows usize".into()))?;
        let bytecode_len = usize::try_from(r.read_u64()?)
            .map_err(|_| DiskCacheError::CorruptFormat("bytecode_len overflows usize".into()))?;
        let content_hash = r.read_hash()?;
        let etag = r.read_opt_str()?;
        let last_modified = r.read_opt_str()?;
        let vary_header = r.read_opt_str()?;
        let stale_while_revalidate_until = r.read_i64()?;
        let stale_if_error_until = r.read_i64()?;
        let entry_crc32 = r.read_u32()?;
        let end = r.position();

        let stored_record_crc = r.read_u32()?;
        let computed_record_crc = Crc32::checksum(&r.data[start..end]);
        if computed_record_crc != stored_record_crc {
            return Err(DiskCacheError::ChecksumMismatch {
                context: format!("index record for {url}"),
                expected: stored_record_crc,
                actual: computed_record_crc,
            });
        }

        Ok(Self {
            cache_key,
            url,
            vary_key,
            entry_id,
            status,
            expires_at,
            stored_at,
            last_used_tick,
            last_accessed_unix,
            hit_count,
            body_len,
            bytecode_len,
            content_hash,
            etag,
            last_modified,
            vary_header,
            stale_while_revalidate_until,
            stale_if_error_until,
            entry_crc32,
        })
    }

    fn to_summary(&self) -> EntrySummary {
        EntrySummary {
            entry_id: self.entry_id,
            url: self.url.clone(),
            vary_key: self.vary_key.clone(),
            status: self.status,
            expires_at: self.expires_at,
            stored_at: self.stored_at,
            body_len: self.body_len,
            bytecode_len: self.bytecode_len,
            content_hash: self.content_hash,
            etag: self.etag.clone(),
            last_modified: self.last_modified.clone(),
            hit_count: self.hit_count,
        }
    }
}

/// Encodes the full `index.nhtc` binary file with header CRC-32, per-record CRC-32,
/// and payload footer CRC-32 + `ENDM`.
fn encode_index_file(
    records: &[&IndexEntryRecord],
    total_body_bytes: usize,
    total_bytecode_bytes: usize,
    tick: u64,
    created_at: i64,
    last_compacted_at: i64,
) -> Vec<u8> {
    let mut w = BinaryWriter::with_capacity(INDEX_HEADER_SIZE + records.len() * 192 + INDEX_FOOTER_SIZE);

    // Header (52 bytes + 4 byte CRC = 56 bytes)
    w.write_bytes_raw(&INDEX_MAGIC);
    w.write_u16(FORMAT_VERSION);
    w.write_u16(0); // flags
    w.write_u32(records.len() as u32);
    w.write_u64(total_body_bytes as u64);
    w.write_u64(total_bytecode_bytes as u64);
    w.write_u64(tick);
    w.write_i64(created_at);
    w.write_i64(last_compacted_at);
    let header_crc = Crc32::checksum(w.as_slice());
    w.write_u32(header_crc);

    let payload_start = w.as_slice().len();
    for rec in records {
        rec.encode_into(&mut w);
    }
    let payload_crc = Crc32::checksum(&w.as_slice()[payload_start..]);
    w.write_u32(payload_crc);
    w.write_bytes_raw(&INDEX_END_MARKER);

    w.into_vec()
}

/// Decoded `index.nhtc` contents.
struct DecodedIndex {
    records: Vec<IndexEntryRecord>,
    tick: u64,
    created_at: i64,
    last_compacted_at: i64,
}

/// Decodes and verifies the `index.nhtc` binary file.
fn decode_index_file(data: &[u8]) -> Result<DecodedIndex, DiskCacheError> {
    if data.len() < INDEX_HEADER_SIZE + INDEX_FOOTER_SIZE {
        return Err(DiskCacheError::CorruptFormat(
            "index file smaller than header + footer".to_string(),
        ));
    }

    let header_bytes = &data[..INDEX_HEADER_SIZE - 4];
    let stored_header_crc = u32::from_le_bytes([
        data[INDEX_HEADER_SIZE - 4],
        data[INDEX_HEADER_SIZE - 3],
        data[INDEX_HEADER_SIZE - 2],
        data[INDEX_HEADER_SIZE - 1],
    ]);
    let computed_header_crc = Crc32::checksum(header_bytes);
    if computed_header_crc != stored_header_crc {
        return Err(DiskCacheError::ChecksumMismatch {
            context: "index header".to_string(),
            expected: stored_header_crc,
            actual: computed_header_crc,
        });
    }

    let mut hr = BinaryReader::new(header_bytes);
    let magic = hr.read_exact(4)?;
    if magic != INDEX_MAGIC {
        return Err(DiskCacheError::CorruptFormat(format!(
            "invalid index magic: {magic:?}"
        )));
    }
    let version = hr.read_u16()?;
    if version != FORMAT_VERSION {
        return Err(DiskCacheError::CorruptFormat(format!(
            "unsupported index version: {version}"
        )));
    }
    let _flags = hr.read_u16()?;
    let entry_count = hr.read_u32()? as usize;
    let _total_body_bytes = hr.read_u64()?;
    let _total_bytecode_bytes = hr.read_u64()?;
    let tick = hr.read_u64()?;
    let created_at = hr.read_i64()?;
    let last_compacted_at = hr.read_i64()?;

    // Verify footer
    let footer_start = data.len() - INDEX_FOOTER_SIZE;
    let payload_slice = &data[INDEX_HEADER_SIZE..footer_start];
    let stored_payload_crc = u32::from_le_bytes([
        data[footer_start],
        data[footer_start + 1],
        data[footer_start + 2],
        data[footer_start + 3],
    ]);
    let end_marker = &data[footer_start + 4..];
    if end_marker != INDEX_END_MARKER {
        return Err(DiskCacheError::CorruptFormat(
            "missing ENDM index footer marker".to_string(),
        ));
    }
    let computed_payload_crc = Crc32::checksum(payload_slice);
    if computed_payload_crc != stored_payload_crc {
        return Err(DiskCacheError::ChecksumMismatch {
            context: "index payload".to_string(),
            expected: stored_payload_crc,
            actual: computed_payload_crc,
        });
    }

    let mut pr = BinaryReader::new(payload_slice);
    let mut records = Vec::with_capacity(entry_count.min(16_384));
    for _ in 0..entry_count {
        records.push(IndexEntryRecord::decode_from(&mut pr)?);
    }
    if pr.remaining() != 0 {
        return Err(DiskCacheError::CorruptFormat(format!(
            "trailing {} bytes in index payload",
            pr.remaining()
        )));
    }

    Ok(DecodedIndex {
        records,
        tick,
        created_at,
        last_compacted_at,
    })
}

// ============================================================================
// Atomic File I/O Helpers
// ============================================================================

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn entry_filename(entry_id: u64) -> String {
    format!("{entry_id:016x}.nhte")
}

fn atomic_write_file(path: &Path, bytes: &[u8], sync: bool) -> Result<(), DiskCacheError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| DiskCacheError::InvalidPath(path.display().to_string()))?;
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp"));

    {
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        if sync {
            file.sync_all()?;
        }
    }

    // On Windows, fs::rename overwrites in modern Rust std, but if a transient sharing
    // error or existing file issue occurs, remove target first and retry once.
    if let Err(err) = fs::rename(&tmp_path, path) {
        if path.exists() {
            let _ = fs::remove_file(path);
            fs::rename(&tmp_path, path).map_err(|_| err)?;
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(DiskCacheError::Io(err.to_string()));
        }
    }

    Ok(())
}

// ============================================================================
// In-Memory Index State + L1 Hot Cache + Eviction Engine
// ============================================================================

#[derive(Debug, Clone)]
struct HotCacheEntry {
    response: Response,
    content_hash: ContentHash,
    bytecode: Option<BytecodeBlob>,
    last_used_tick: u64,
}

#[derive(Debug)]
struct IndexState {
    entries: HashMap<String, IndexEntryRecord>,
    /// Maps normalized URL -> list of `cache_key`s (for Vary variants).
    url_variants: HashMap<String, Vec<String>>,
    /// L1 in-memory hot cache keyed by `cache_key`.
    hot_cache: HashMap<String, HotCacheEntry>,
    total_body_bytes: usize,
    total_bytecode_bytes: usize,
    next_entry_id: u64,
    tick: u64,
    created_at: i64,
    last_compacted_at: i64,
    dirty: bool,
    stats: DiskCacheStats,
}

impl IndexState {
    fn new(now: i64) -> Self {
        Self {
            entries: HashMap::new(),
            url_variants: HashMap::new(),
            hot_cache: HashMap::new(),
            total_body_bytes: 0,
            total_bytecode_bytes: 0,
            next_entry_id: 1,
            tick: 0,
            created_at: now,
            last_compacted_at: now,
            dirty: false,
            stats: DiskCacheStats::default(),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    fn alloc_entry_id(&mut self) -> u64 {
        let id = self.next_entry_id;
        self.next_entry_id += 1;
        id
    }

    fn insert_record(&mut self, record: IndexEntryRecord) {
        let key = record.cache_key.clone();
        let url = record.url.clone();

        if let Some(old) = self.entries.remove(&key) {
            self.total_body_bytes = self.total_body_bytes.saturating_sub(old.body_len);
            self.total_bytecode_bytes = self.total_bytecode_bytes.saturating_sub(old.bytecode_len);
        }

        self.total_body_bytes += record.body_len;
        self.total_bytecode_bytes += record.bytecode_len;
        if record.entry_id >= self.next_entry_id {
            self.next_entry_id = record.entry_id + 1;
        }
        self.entries.insert(key.clone(), record);

        let variants = self.url_variants.entry(url).or_default();
        if !variants.contains(&key) {
            variants.push(key);
        }
        self.dirty = true;
    }

    fn remove_record(&mut self, cache_key: &str) -> Option<IndexEntryRecord> {
        let removed = self.entries.remove(cache_key)?;
        self.total_body_bytes = self.total_body_bytes.saturating_sub(removed.body_len);
        self.total_bytecode_bytes = self.total_bytecode_bytes.saturating_sub(removed.bytecode_len);
        self.hot_cache.remove(cache_key);

        if let Some(variants) = self.url_variants.get_mut(&removed.url) {
            variants.retain(|k| k != cache_key);
            if variants.is_empty() {
                self.url_variants.remove(&removed.url);
            }
        }
        self.dirty = true;
        Some(removed)
    }

    fn insert_hot(&mut self, cache_key: String, hot: HotCacheEntry, max_hot: usize) {
        if max_hot == 0 {
            return;
        }
        self.hot_cache.insert(cache_key, hot);
        while self.hot_cache.len() > max_hot {
            let lru_key = self
                .hot_cache
                .iter()
                .min_by_key(|(_, v)| v.last_used_tick)
                .map(|(k, _)| k.clone());
            if let Some(k) = lru_key {
                self.hot_cache.remove(&k);
            } else {
                break;
            }
        }
    }

    /// Finds the matching `cache_key` for `(url, request_headers)` considering `Vary`.
    fn find_matching_key(&self, url: &str, request_headers: &[(&str, &str)]) -> Option<String> {
        let variants = self.url_variants.get(url)?;
        for key in variants {
            if let Some(rec) = self.entries.get(key)
                && let Some(expected_vary_key) =
                    compute_vary_key(rec.vary_header.as_deref(), request_headers)
                && rec.vary_key == expected_vary_key
            {
                return Some(key.clone());
            }
        }
        None
    }

    /// Picks the best eviction candidate: expired entries first (oldest `expires_at`),
    /// then least recently used (`last_used_tick`).
    fn pick_eviction_candidate(&self, now_secs: i64, protect_key: Option<&str>) -> Option<String> {
        self.entries
            .iter()
            .filter(|(k, _)| Some(k.as_str()) != protect_key)
            .min_by_key(|(_, rec)| {
                let is_fresh = rec.expires_at > now_secs;
                (is_fresh, rec.last_used_tick, rec.expires_at)
            })
            .map(|(k, _)| k.clone())
    }
}

// ============================================================================
// DiskResourceCache Public Implementation
// ============================================================================

/// Persistent RFC 9111 HTTP Disk Cache with `NHTC` v1 binary index, CRC-32 checksums,
/// `Vary` support, `304 Not Modified` revalidation, and `E-08` compiled JS bytecode caching.
#[derive(Debug)]
pub struct DiskResourceCache {
    root_dir: PathBuf,
    entries_dir: PathBuf,
    index_path: PathBuf,
    config: DiskCacheConfig,
    state: Mutex<IndexState>,
}

impl DiskResourceCache {
    /// Opens or creates a persistent disk cache at `root_dir` with default configuration.
    pub fn open_default(root_dir: impl AsRef<Path>) -> Result<Self, DiskCacheError> {
        Self::open(root_dir, DiskCacheConfig::default())
    }

    /// Opens or creates a persistent disk cache at `root_dir` with custom `config`.
    pub fn open(root_dir: impl AsRef<Path>, config: DiskCacheConfig) -> Result<Self, DiskCacheError> {
        let root_dir = root_dir.as_ref().to_path_buf();
        let entries_dir = root_dir.join("entries");
        let index_path = root_dir.join("index.nhtc");

        fs::create_dir_all(&entries_dir)?;

        let now = now_unix_secs();
        let mut state = IndexState::new(now);

        if index_path.exists() {
            match fs::read(&index_path).map_err(DiskCacheError::from).and_then(|bytes| decode_index_file(&bytes)) {
                Ok(decoded) => {
                    state.tick = decoded.tick;
                    state.created_at = decoded.created_at;
                    state.last_compacted_at = decoded.last_compacted_at;
                    for rec in decoded.records {
                        let valid = if config.verify_entries_on_open {
                            let path = entries_dir.join(entry_filename(rec.entry_id));
                            match fs::read(&path) {
                                Ok(data) => DiskEntryFile::decode(
                                    &data,
                                    true,
                                    config.max_entry_bytes,
                                    config.max_bytecode_bytes,
                                )
                                .is_ok(),
                                Err(_) => false,
                            }
                        } else {
                            true
                        };

                        if valid {
                            state.insert_record(rec);
                        } else {
                            state.stats.crc_errors += 1;
                            let _ = fs::remove_file(entries_dir.join(entry_filename(rec.entry_id)));
                        }
                    }
                    state.dirty = false;
                }
                Err(_) if config.auto_rebuild_on_corrupt_index => {
                    state.stats.crc_errors += 1;
                    let cache = Self {
                        root_dir,
                        entries_dir,
                        index_path,
                        config,
                        state: Mutex::new(state),
                    };
                    cache.rebuild_index_from_entries()?;
                    return Ok(cache);
                }
                Err(e) => return Err(e),
            }
        } else {
            // Fresh cache: write initial empty index.
            let cache = Self {
                root_dir,
                entries_dir,
                index_path,
                config,
                state: Mutex::new(state),
            };
            cache.flush_index()?;
            return Ok(cache);
        }

        Ok(Self {
            root_dir,
            entries_dir,
            index_path,
            config,
            state: Mutex::new(state),
        })
    }

    /// Returns the root directory of this disk cache.
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// Returns the configuration used by this disk cache.
    pub fn config(&self) -> &DiskCacheConfig {
        &self.config
    }

    /// Stores an HTTP response using the current wall-clock time.
    pub fn store(
        &self,
        url: &str,
        request_headers: &[(&str, &str)],
        response: Response,
    ) -> Result<StoreOutcome, DiskCacheError> {
        self.store_at(url, request_headers, response, now_unix_secs())
    }

    /// Stores an HTTP response using an explicit Unix timestamp `now_secs`.
    pub fn store_at(
        &self,
        url: &str,
        request_headers: &[(&str, &str)],
        response: Response,
        now_secs: i64,
    ) -> Result<StoreOutcome, DiskCacheError> {
        if response.body.len() > self.config.max_entry_bytes
            || response.body.len() > self.config.max_bytes
        {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            st.stats.store_rejections += 1;
            return Ok(StoreOutcome::NotStored(StoreRejectionReason::BodyTooLarge));
        }

        let ttl = match evaluate_freshness(&response, now_secs, &self.config) {
            Ok(ttl) => ttl,
            Err(reason) => {
                let mut st = self.state.lock().expect("disk cache mutex poisoned");
                st.stats.store_rejections += 1;
                return Ok(StoreOutcome::NotStored(reason));
            }
        };

        let vary_header = response_header(&response, "vary").map(str::to_string);
        let Some(vary_key) = compute_vary_key(vary_header.as_deref(), request_headers) else {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            st.stats.store_rejections += 1;
            return Ok(StoreOutcome::NotStored(StoreRejectionReason::VaryStar));
        };

        let cache_key = make_cache_key(url, &vary_key);
        let content_hash = ContentHash::of(&response.body);
        let expires_at = now_secs.saturating_add(ttl);
        let cc = parse_response_cache_control(&response);
        let stale_while_revalidate_until = cc
            .stale_while_revalidate
            .map(|swr| expires_at.saturating_add(swr))
            .unwrap_or(expires_at);
        let stale_if_error_until = cc
            .stale_if_error
            .map(|sie| expires_at.saturating_add(sie))
            .unwrap_or(expires_at);

        let etag = response_header(&response, "etag").map(str::to_string);
        let last_modified = response_header(&response, "last-modified").map(str::to_string);

        let (entry_id, existing_bytecode) = {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            if let Some(existing) = st.entries.get(&cache_key).cloned() {
                // Preserve bytecode if content hash is unchanged!
                let preserved_bc = if existing.content_hash == content_hash && existing.bytecode_len > 0 {
                    self.read_bytecode_for_entry_locked(&st, &cache_key, existing.entry_id)
                } else {
                    None
                };
                (existing.entry_id, preserved_bc)
            } else {
                (st.alloc_entry_id(), None)
            }
        };

        let bytecode_len = existing_bytecode.as_ref().map_or(0, |b| b.bytes.len());
        let entry_file = DiskEntryFile {
            entry_id,
            url: url.to_string(),
            vary_key: vary_key.clone(),
            response: response.clone(),
            content_hash,
            expires_at,
            stored_at: now_secs,
            bytecode: existing_bytecode.clone(),
        };

        let encoded = entry_file.encode();
        let entry_crc32 = Crc32::checksum(&encoded[..encoded.len() - 4]);
        let entry_path = self.entries_dir.join(entry_filename(entry_id));
        atomic_write_file(&entry_path, &encoded, self.config.sync_on_write)?;

        let mut evicted_ids = Vec::new();
        {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            let tick = st.next_tick();
            st.stats.disk_writes += 1;
            st.stats.stores += 1;

            let record = IndexEntryRecord {
                cache_key: cache_key.clone(),
                url: url.to_string(),
                vary_key,
                entry_id,
                status: response.status,
                expires_at,
                stored_at: now_secs,
                last_used_tick: tick,
                last_accessed_unix: now_secs,
                hit_count: 0,
                body_len: response.body.len(),
                bytecode_len,
                content_hash,
                etag,
                last_modified,
                vary_header,
                stale_while_revalidate_until,
                stale_if_error_until,
                entry_crc32,
            };
            st.insert_record(record);
            st.insert_hot(
                cache_key.clone(),
                HotCacheEntry {
                    response,
                    content_hash,
                    bytecode: existing_bytecode,
                    last_used_tick: tick,
                },
                self.config.hot_cache_entries,
            );

            // Evict if over entry count or byte budget
            while st.entries.len() > self.config.max_entries
                || st.total_body_bytes > self.config.max_bytes
                || st.total_bytecode_bytes > self.config.max_bytecode_bytes
            {
                let Some(evict_key) = st.pick_eviction_candidate(now_secs, Some(&cache_key)) else {
                    break;
                };
                if let Some(evicted) = st.remove_record(&evict_key) {
                    st.stats.evictions += 1;
                    evicted_ids.push(evicted.entry_id);
                } else {
                    break;
                }
            }
        }

        for eid in &evicted_ids {
            let _ = fs::remove_file(self.entries_dir.join(entry_filename(*eid)));
        }

        if self.config.flush_index_on_write {
            self.flush_index()?;
        }

        Ok(StoreOutcome::Stored {
            entry_id,
            expires_at,
            content_hash,
            evicted_count: evicted_ids.len(),
        })
    }

    fn read_bytecode_for_entry_locked(
        &self,
        st: &IndexState,
        cache_key: &str,
        entry_id: u64,
    ) -> Option<BytecodeBlob> {
        if let Some(hot) = st.hot_cache.get(cache_key) {
            return hot.bytecode.clone();
        }
        let path = self.entries_dir.join(entry_filename(entry_id));
        let data = fs::read(path).ok()?;
        let (entry, _) = DiskEntryFile::decode(
            &data,
            self.config.verify_crc_on_read,
            self.config.max_entry_bytes,
            self.config.max_bytecode_bytes,
        )
        .ok()?;
        entry.bytecode
    }

    /// Looks up a URL + request headers using the current wall-clock time.
    pub fn lookup(&self, url: &str, request_headers: &[(&str, &str)]) -> DiskLookup {
        self.lookup_at(url, request_headers, now_unix_secs())
    }

    /// Looks up a URL + request headers at an explicit Unix timestamp `now_secs`.
    pub fn lookup_at(
        &self,
        url: &str,
        request_headers: &[(&str, &str)],
        now_secs: i64,
    ) -> DiskLookup {
        self.lookup_with_request_cc(url, request_headers, &CacheControl::default(), now_secs)
    }

    /// Looks up a URL + request headers while honoring request `Cache-Control` directives
    /// (`no-cache`, `no-store`, `max-age`, `min-fresh`, `max-stale`, `only-if-cached`).
    pub fn lookup_with_request_cc(
        &self,
        url: &str,
        request_headers: &[(&str, &str)],
        request_cc: &CacheControl,
        now_secs: i64,
    ) -> DiskLookup {
        if request_cc.no_store {
            return DiskLookup::Miss;
        }

        let (cache_key, record) = {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            let Some(key) = st.find_matching_key(url, request_headers) else {
                st.stats.misses += 1;
                return DiskLookup::Miss;
            };
            let Some(rec) = st.entries.get(&key).cloned() else {
                st.stats.misses += 1;
                return DiskLookup::Miss;
            };
            (key, rec)
        };

        // Load from L1 hot cache or disk
        let loaded = self.load_entry_data(&cache_key, &record);
        let (response, content_hash, bytecode) = match loaded {
            Ok(data) => data,
            Err(_) => {
                // Quarantine corrupt/missing entry
                let mut st = self.state.lock().expect("disk cache mutex poisoned");
                st.stats.crc_errors += 1;
                st.stats.misses += 1;
                st.remove_record(&cache_key);
                let _ = fs::remove_file(self.entries_dir.join(entry_filename(record.entry_id)));
                return DiskLookup::Miss;
            }
        };

        let age_secs = (now_secs - record.stored_at).max(0);
        let mut ttl_remaining_secs = record.expires_at - now_secs;

        if let Some(req_max_age) = request_cc.max_age {
            let req_expires_at = record.stored_at.saturating_add(req_max_age);
            ttl_remaining_secs = ttl_remaining_secs.min(req_expires_at - now_secs);
        }

        let min_fresh = request_cc.min_fresh.unwrap_or(0);
        let force_revalidate = request_cc.no_cache || request_cc.max_age == Some(0);

        let is_fresh = !force_revalidate && ttl_remaining_secs > min_fresh;

        if is_fresh {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            let tick = st.next_tick();
            if let Some(rec) = st.entries.get_mut(&cache_key) {
                rec.last_used_tick = tick;
                rec.last_accessed_unix = now_secs;
                rec.hit_count += 1;
            }
            if let Some(hot) = st.hot_cache.get_mut(&cache_key) {
                hot.last_used_tick = tick;
            }
            st.stats.hits += 1;
            return DiskLookup::Fresh(CachedHit {
                response,
                content_hash,
                bytecode,
                age_secs,
                ttl_remaining_secs,
                entry_id: record.entry_id,
            });
        }

        // Check max-stale if caller allows stale responses
        if !force_revalidate
            && let Some(max_stale_limit) = request_cc.max_stale
        {
            let staleness = (now_secs - record.expires_at).max(0);
            let within_limit = match max_stale_limit {
                Some(limit) => staleness <= limit,
                None => true,
            };
            if within_limit {
                let mut st = self.state.lock().expect("disk cache mutex poisoned");
                let tick = st.next_tick();
                if let Some(rec) = st.entries.get_mut(&cache_key) {
                    rec.last_used_tick = tick;
                    rec.last_accessed_unix = now_secs;
                    rec.hit_count += 1;
                }
                st.stats.hits += 1;
                return DiskLookup::Fresh(CachedHit {
                    response,
                    content_hash,
                    bytecode,
                    age_secs,
                    ttl_remaining_secs: 0,
                    entry_id: record.entry_id,
                });
            }
        }

        if record.has_validator() {
            let stale_while_revalidate = now_secs <= record.stale_while_revalidate_until
                && record.stale_while_revalidate_until > record.expires_at;
            let stale_if_error = now_secs <= record.stale_if_error_until
                && record.stale_if_error_until > record.expires_at;

            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            let tick = st.next_tick();
            if let Some(rec) = st.entries.get_mut(&cache_key) {
                rec.last_used_tick = tick;
                rec.last_accessed_unix = now_secs;
            }
            st.stats.stale_hits += 1;
            return DiskLookup::Stale {
                if_none_match: record.etag,
                if_modified_since: record.last_modified,
                stale_while_revalidate,
                stale_if_error,
                stale_response: response,
                bytecode,
            };
        }

        // Stale without validator -> Miss
        let mut st = self.state.lock().expect("disk cache mutex poisoned");
        st.stats.misses += 1;
        DiskLookup::Miss
    }

    fn load_entry_data(
        &self,
        cache_key: &str,
        record: &IndexEntryRecord,
    ) -> Result<(Response, ContentHash, Option<BytecodeBlob>), DiskCacheError> {
        {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            if let Some(hot) = st.hot_cache.get(cache_key).cloned() {
                st.stats.hot_hits += 1;
                return Ok((hot.response, hot.content_hash, hot.bytecode));
            }
        }

        let path = self.entries_dir.join(entry_filename(record.entry_id));
        let bytes = fs::read(&path)?;
        let (entry, file_crc) = DiskEntryFile::decode(
            &bytes,
            self.config.verify_crc_on_read,
            self.config.max_entry_bytes,
            self.config.max_bytecode_bytes,
        )?;

        if self.config.verify_crc_on_read && file_crc != record.entry_crc32 {
            return Err(DiskCacheError::ChecksumMismatch {
                context: format!("entry {} index vs file", record.entry_id),
                expected: record.entry_crc32,
                actual: file_crc,
            });
        }

        let mut st = self.state.lock().expect("disk cache mutex poisoned");
        st.stats.disk_reads += 1;
        let tick = st.next_tick();
        st.insert_hot(
            cache_key.to_string(),
            HotCacheEntry {
                response: entry.response.clone(),
                content_hash: entry.content_hash,
                bytecode: entry.bytecode.clone(),
                last_used_tick: tick,
            },
            self.config.hot_cache_entries,
        );

        Ok((entry.response, entry.content_hash, entry.bytecode))
    }

    /// Revalidates a stale entry after receiving `304 Not Modified` from the origin server.
    /// Merges updated headers and recalculates freshness without re-downloading the body,
    /// preserving any cached `E-08` bytecode.
    pub fn revalidate_304(
        &self,
        url: &str,
        request_headers: &[(&str, &str)],
        response_304: &Response,
    ) -> Result<Option<Response>, DiskCacheError> {
        self.revalidate_304_at(url, request_headers, response_304, now_unix_secs())
    }

    /// Revalidates a stale entry at an explicit Unix timestamp `now_secs`.
    pub fn revalidate_304_at(
        &self,
        url: &str,
        request_headers: &[(&str, &str)],
        response_304: &Response,
        now_secs: i64,
    ) -> Result<Option<Response>, DiskCacheError> {
        let (cache_key, record) = {
            let st = self.state.lock().expect("disk cache mutex poisoned");
            let Some(key) = st.find_matching_key(url, request_headers) else {
                return Ok(None);
            };
            let Some(rec) = st.entries.get(&key).cloned() else {
                return Ok(None);
            };
            (key, rec)
        };

        let (mut cached_resp, content_hash, bytecode) =
            match self.load_entry_data(&cache_key, &record) {
                Ok(data) => data,
                Err(_) => return Ok(None),
            };

        // Merge headers from 304 response into cached response (RFC 9111 §3.2)
        for (k, v) in &response_304.headers {
            cached_resp.headers.insert(k.clone(), v.clone());
        }
        if !response_304.raw_headers.is_empty() {
            let updated_names: HashSet<String> = response_304
                .raw_headers
                .iter()
                .map(|(k, _)| k.to_ascii_lowercase())
                .collect();
            cached_resp
                .raw_headers
                .retain(|(k, _)| !updated_names.contains(&k.to_ascii_lowercase()));
            cached_resp
                .raw_headers
                .extend(response_304.raw_headers.iter().cloned());
        }

        let new_ttl = match evaluate_freshness(&cached_resp, now_secs, &self.config) {
            Ok(ttl) => ttl,
            Err(_) => {
                // Server changed headers to no-store or Vary: *; evict entry
                let mut st = self.state.lock().expect("disk cache mutex poisoned");
                st.remove_record(&cache_key);
                let _ = fs::remove_file(self.entries_dir.join(entry_filename(record.entry_id)));
                return Ok(Some(cached_resp));
            }
        };

        let new_expires_at = now_secs.saturating_add(new_ttl);
        let cc = parse_response_cache_control(&cached_resp);
        let swr_until = cc
            .stale_while_revalidate
            .map(|swr| new_expires_at.saturating_add(swr))
            .unwrap_or(new_expires_at);
        let sie_until = cc
            .stale_if_error
            .map(|sie| new_expires_at.saturating_add(sie))
            .unwrap_or(new_expires_at);

        let entry_file = DiskEntryFile {
            entry_id: record.entry_id,
            url: record.url.clone(),
            vary_key: record.vary_key.clone(),
            response: cached_resp.clone(),
            content_hash,
            expires_at: new_expires_at,
            stored_at: now_secs,
            bytecode: bytecode.clone(),
        };
        let encoded = entry_file.encode();
        let entry_crc32 = Crc32::checksum(&encoded[..encoded.len() - 4]);
        let path = self.entries_dir.join(entry_filename(record.entry_id));
        atomic_write_file(&path, &encoded, self.config.sync_on_write)?;

        {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            let tick = st.next_tick();
            st.stats.disk_writes += 1;
            st.stats.revalidations_304 += 1;

            if let Some(rec) = st.entries.get_mut(&cache_key) {
                rec.expires_at = new_expires_at;
                rec.stored_at = now_secs;
                rec.last_used_tick = tick;
                rec.last_accessed_unix = now_secs;
                rec.etag = response_header(&cached_resp, "etag").map(str::to_string);
                rec.last_modified =
                    response_header(&cached_resp, "last-modified").map(str::to_string);
                rec.stale_while_revalidate_until = swr_until;
                rec.stale_if_error_until = sie_until;
                rec.entry_crc32 = entry_crc32;
            }
            st.dirty = true;
            st.insert_hot(
                cache_key,
                HotCacheEntry {
                    response: cached_resp.clone(),
                    content_hash,
                    bytecode,
                    last_used_tick: tick,
                },
                self.config.hot_cache_entries,
            );
        }

        if self.config.flush_index_on_write {
            self.flush_index()?;
        }

        Ok(Some(cached_resp))
    }

    // ========================================================================
    // E-08 Bytecode Cache (Keyed by Script URL + Content Hash)
    // ========================================================================

    /// Stores compiled JavaScript bytecode (`E-08`) for a cached script URL,
    /// keyed by `(url, content_hash)` so `priti12` skips re-parsing on repeat loads.
    ///
    /// Returns `Ok(true)` if the bytecode was attached and persisted, or `Ok(false)` if
    /// no matching entry exists or `content_hash` does not match the cached script body.
    pub fn store_bytecode(
        &self,
        url: &str,
        request_headers: &[(&str, &str)],
        content_hash: ContentHash,
        bytecode_version: u32,
        bytecode: Vec<u8>,
    ) -> Result<bool, DiskCacheError> {
        self.store_bytecode_at(
            url,
            request_headers,
            content_hash,
            bytecode_version,
            bytecode,
            now_unix_secs(),
        )
    }

    /// Stores compiled JS bytecode at an explicit Unix timestamp `now_secs`.
    pub fn store_bytecode_at(
        &self,
        url: &str,
        request_headers: &[(&str, &str)],
        content_hash: ContentHash,
        bytecode_version: u32,
        bytecode: Vec<u8>,
        now_secs: i64,
    ) -> Result<bool, DiskCacheError> {
        if bytecode.len() > self.config.max_bytecode_bytes {
            return Err(DiskCacheError::EntryTooLarge {
                size: bytecode.len(),
                limit: self.config.max_bytecode_bytes,
            });
        }

        let (cache_key, record) = {
            let st = self.state.lock().expect("disk cache mutex poisoned");
            let Some(key) = st.find_matching_key(url, request_headers) else {
                return Ok(false);
            };
            let Some(rec) = st.entries.get(&key).cloned() else {
                return Ok(false);
            };
            (key, rec)
        };

        if record.content_hash != content_hash {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            st.stats.bytecode_invalidations += 1;
            return Ok(false);
        }

        let (response, _, _) = self.load_entry_data(&cache_key, &record)?;
        let blob = BytecodeBlob {
            bytecode_version,
            script_url: url.to_string(),
            source_hash: content_hash,
            compiled_at: now_secs,
            bytes: bytecode,
        };
        let blob_len = blob.bytes.len();

        let entry_file = DiskEntryFile {
            entry_id: record.entry_id,
            url: record.url.clone(),
            vary_key: record.vary_key.clone(),
            response: response.clone(),
            content_hash,
            expires_at: record.expires_at,
            stored_at: record.stored_at,
            bytecode: Some(blob.clone()),
        };

        let encoded = entry_file.encode();
        let entry_crc32 = Crc32::checksum(&encoded[..encoded.len() - 4]);
        let path = self.entries_dir.join(entry_filename(record.entry_id));
        atomic_write_file(&path, &encoded, self.config.sync_on_write)?;

        let mut evicted_ids = Vec::new();
        {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            let tick = st.next_tick();
            st.stats.disk_writes += 1;

            let old_bc_len = st
                .entries
                .get(&cache_key)
                .map_or(0, |r| r.bytecode_len);
            st.total_bytecode_bytes = st
                .total_bytecode_bytes
                .saturating_sub(old_bc_len)
                .saturating_add(blob_len);

            if let Some(rec) = st.entries.get_mut(&cache_key) {
                rec.bytecode_len = blob_len;
                rec.entry_crc32 = entry_crc32;
                rec.last_used_tick = tick;
            }
            st.dirty = true;
            st.insert_hot(
                cache_key.clone(),
                HotCacheEntry {
                    response,
                    content_hash,
                    bytecode: Some(blob),
                    last_used_tick: tick,
                },
                self.config.hot_cache_entries,
            );

            while st.total_bytecode_bytes > self.config.max_bytecode_bytes {
                let Some(evict_key) = st.pick_eviction_candidate(now_secs, Some(&cache_key)) else {
                    break;
                };
                if let Some(evicted) = st.remove_record(&evict_key) {
                    st.stats.evictions += 1;
                    evicted_ids.push(evicted.entry_id);
                } else {
                    break;
                }
            }
        }

        for eid in &evicted_ids {
            let _ = fs::remove_file(self.entries_dir.join(entry_filename(*eid)));
        }

        if self.config.flush_index_on_write {
            self.flush_index()?;
        }

        Ok(true)
    }

    /// Retrieves compiled JS bytecode (`E-08`) for `url` if the cached script's
    /// content hash matches `expected_content_hash`.
    ///
    /// If the script body changed (`content_hash != expected_content_hash`), returns `None`
    /// and records a bytecode invalidation.
    pub fn lookup_bytecode(
        &self,
        url: &str,
        request_headers: &[(&str, &str)],
        expected_content_hash: ContentHash,
    ) -> Option<BytecodeHit> {
        let (cache_key, record) = {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            let Some(key) = st.find_matching_key(url, request_headers) else {
                st.stats.bytecode_misses += 1;
                return None;
            };
            let Some(rec) = st.entries.get(&key).cloned() else {
                st.stats.bytecode_misses += 1;
                return None;
            };
            if rec.bytecode_len == 0 {
                st.stats.bytecode_misses += 1;
                return None;
            }
            if rec.content_hash != expected_content_hash {
                st.stats.bytecode_invalidations += 1;
                st.stats.bytecode_misses += 1;
                return None;
            }
            (key, rec)
        };

        let Ok((_, _, Some(blob))) = self.load_entry_data(&cache_key, &record) else {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            st.stats.bytecode_misses += 1;
            return None;
        };

        if blob.source_hash != expected_content_hash {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            st.stats.bytecode_invalidations += 1;
            st.stats.bytecode_misses += 1;
            return None;
        }

        let mut st = self.state.lock().expect("disk cache mutex poisoned");
        st.stats.bytecode_hits += 1;
        Some(BytecodeHit {
            script_url: blob.script_url,
            content_hash: blob.source_hash,
            bytecode_version: blob.bytecode_version,
            bytecode: blob.bytes,
            compiled_at: blob.compiled_at,
        })
    }

    /// Removes any cached bytecode attached to `url` while keeping the HTTP response.
    pub fn invalidate_bytecode(
        &self,
        url: &str,
        request_headers: &[(&str, &str)],
    ) -> Result<bool, DiskCacheError> {
        let (cache_key, record) = {
            let st = self.state.lock().expect("disk cache mutex poisoned");
            let Some(key) = st.find_matching_key(url, request_headers) else {
                return Ok(false);
            };
            let Some(rec) = st.entries.get(&key).cloned() else {
                return Ok(false);
            };
            if rec.bytecode_len == 0 {
                return Ok(false);
            }
            (key, rec)
        };

        let (response, content_hash, _) = self.load_entry_data(&cache_key, &record)?;
        let entry_file = DiskEntryFile {
            entry_id: record.entry_id,
            url: record.url.clone(),
            vary_key: record.vary_key.clone(),
            response: response.clone(),
            content_hash,
            expires_at: record.expires_at,
            stored_at: record.stored_at,
            bytecode: None,
        };
        let encoded = entry_file.encode();
        let entry_crc32 = Crc32::checksum(&encoded[..encoded.len() - 4]);
        let path = self.entries_dir.join(entry_filename(record.entry_id));
        atomic_write_file(&path, &encoded, self.config.sync_on_write)?;

        {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            let tick = st.next_tick();
            st.stats.disk_writes += 1;
            st.stats.bytecode_invalidations += 1;
            let old_len = st.entries.get(&cache_key).map_or(0, |r| r.bytecode_len);
            st.total_bytecode_bytes = st.total_bytecode_bytes.saturating_sub(old_len);
            if let Some(rec) = st.entries.get_mut(&cache_key) {
                rec.bytecode_len = 0;
                rec.entry_crc32 = entry_crc32;
            }
            st.dirty = true;
            st.insert_hot(
                cache_key,
                HotCacheEntry {
                    response,
                    content_hash,
                    bytecode: None,
                    last_used_tick: tick,
                },
                self.config.hot_cache_entries,
            );
        }

        if self.config.flush_index_on_write {
            self.flush_index()?;
        }

        Ok(true)
    }

    // ========================================================================
    // Maintenance, Persistence, Compaction & Integrity
    // ========================================================================

    /// Removes all cached variants for `url` from memory and disk.
    pub fn invalidate_url(&self, url: &str) -> Result<usize, DiskCacheError> {
        let removed_ids = {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            let keys = st.url_variants.get(url).cloned().unwrap_or_default();
            let mut ids = Vec::with_capacity(keys.len());
            for key in keys {
                if let Some(rec) = st.remove_record(&key) {
                    ids.push(rec.entry_id);
                }
            }
            ids
        };

        let count = removed_ids.len();
        for eid in removed_ids {
            let _ = fs::remove_file(self.entries_dir.join(entry_filename(eid)));
        }
        if count > 0 && self.config.flush_index_on_write {
            self.flush_index()?;
        }
        Ok(count)
    }

    /// Clears all entries from memory and disk, writing an empty `index.nhtc`.
    pub fn clear(&self) -> Result<(), DiskCacheError> {
        let entry_ids = {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            let ids: Vec<u64> = st.entries.values().map(|r| r.entry_id).collect();
            st.entries.clear();
            st.url_variants.clear();
            st.hot_cache.clear();
            st.total_body_bytes = 0;
            st.total_bytecode_bytes = 0;
            st.dirty = true;
            ids
        };

        for eid in entry_ids {
            let _ = fs::remove_file(self.entries_dir.join(entry_filename(eid)));
        }
        self.flush_index()
    }

    /// Persists the `index.nhtc` binary index atomically to disk.
    pub fn flush_index(&self) -> Result<(), DiskCacheError> {
        let encoded = {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            let mut records: Vec<&IndexEntryRecord> = st.entries.values().collect();
            records.sort_by_key(|r| r.entry_id);
            let bytes = encode_index_file(
                &records,
                st.total_body_bytes,
                st.total_bytecode_bytes,
                st.tick,
                st.created_at,
                st.last_compacted_at,
            );
            st.dirty = false;
            st.stats.index_flushes += 1;
            bytes
        };

        atomic_write_file(&self.index_path, &encoded, self.config.sync_on_write)
    }

    /// Removes orphaned `.nhte` files and prunes any missing or corrupted indexed entries.
    pub fn compact(&self) -> Result<CompactionReport, DiskCacheError> {
        let mut report = CompactionReport::default();

        let indexed: Vec<(String, u64, u32)> = {
            let st = self.state.lock().expect("disk cache mutex poisoned");
            st.entries
                .iter()
                .map(|(k, r)| (k.clone(), r.entry_id, r.entry_crc32))
                .collect()
        };

        let mut valid_ids = HashSet::new();
        let mut keys_to_remove = Vec::new();

        for (key, eid, expected_crc) in indexed {
            let path = self.entries_dir.join(entry_filename(eid));
            if !path.exists() {
                report.missing_entries_pruned += 1;
                keys_to_remove.push(key);
                continue;
            }
            match fs::read(&path) {
                Ok(data) => {
                    match DiskEntryFile::decode(
                        &data,
                        true,
                        self.config.max_entry_bytes,
                        self.config.max_bytecode_bytes,
                    ) {
                        Ok((_, actual_crc)) if actual_crc == expected_crc => {
                            valid_ids.insert(entry_filename(eid));
                        }
                        _ => {
                            report.corrupt_entries_pruned += 1;
                            report.bytes_reclaimed += data.len();
                            let _ = fs::remove_file(&path);
                            keys_to_remove.push(key);
                        }
                    }
                }
                Err(_) => {
                    report.missing_entries_pruned += 1;
                    keys_to_remove.push(key);
                }
            }
        }

        if let Ok(read_dir) = fs::read_dir(&self.entries_dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if let Some(name) = path.file_name().and_then(|n| n.to_str())
                    && name.ends_with(".nhte")
                    && !valid_ids.contains(name)
                {
                    if let Ok(meta) = entry.metadata() {
                        report.bytes_reclaimed += meta.len() as usize;
                    }
                    if fs::remove_file(&path).is_ok() {
                        report.orphan_files_removed += 1;
                    }
                }
            }
        }

        {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            for key in keys_to_remove {
                st.remove_record(&key);
            }
            st.last_compacted_at = now_unix_secs();
            st.dirty = true;
        }

        self.flush_index()?;
        Ok(report)
    }

    /// Rebuilds the in-memory index and `index.nhtc` by scanning `entries/*.nhte`
    /// and validating each file's CRC-32 checksum.
    pub fn rebuild_index_from_entries(&self) -> Result<RebuildReport, DiskCacheError> {
        let mut report = RebuildReport::default();
        let mut recovered = Vec::new();
        let now = now_unix_secs();

        if let Ok(read_dir) = fs::read_dir(&self.entries_dir) {
            for dir_entry in read_dir.flatten() {
                let path = dir_entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !name.ends_with(".nhte") {
                    continue;
                }
                report.files_scanned += 1;
                match fs::read(&path) {
                    Ok(data) => {
                        match DiskEntryFile::decode(
                            &data,
                            true,
                            self.config.max_entry_bytes,
                            self.config.max_bytecode_bytes,
                        ) {
                            Ok((entry, crc)) => {
                                let cache_key = make_cache_key(&entry.url, &entry.vary_key);
                                let etag =
                                    response_header(&entry.response, "etag").map(str::to_string);
                                let last_modified =
                                    response_header(&entry.response, "last-modified")
                                        .map(str::to_string);
                                let vary_header =
                                    response_header(&entry.response, "vary").map(str::to_string);
                                let cc = parse_response_cache_control(&entry.response);
                                let swr_until = cc
                                    .stale_while_revalidate
                                    .map(|s| entry.expires_at.saturating_add(s))
                                    .unwrap_or(entry.expires_at);
                                let sie_until = cc
                                    .stale_if_error
                                    .map(|s| entry.expires_at.saturating_add(s))
                                    .unwrap_or(entry.expires_at);

                                recovered.push(IndexEntryRecord {
                                    cache_key,
                                    url: entry.url,
                                    vary_key: entry.vary_key,
                                    entry_id: entry.entry_id,
                                    status: entry.response.status,
                                    expires_at: entry.expires_at,
                                    stored_at: entry.stored_at,
                                    last_used_tick: entry.entry_id,
                                    last_accessed_unix: now,
                                    hit_count: 0,
                                    body_len: entry.response.body.len(),
                                    bytecode_len: entry
                                        .bytecode
                                        .as_ref()
                                        .map_or(0, |b| b.bytes.len()),
                                    content_hash: entry.content_hash,
                                    etag,
                                    last_modified,
                                    vary_header,
                                    stale_while_revalidate_until: swr_until,
                                    stale_if_error_until: sie_until,
                                    entry_crc32: crc,
                                });
                                report.entries_recovered += 1;
                            }
                            Err(_) => {
                                report.corrupt_files_skipped += 1;
                            }
                        }
                    }
                    Err(_) => {
                        report.corrupt_files_skipped += 1;
                    }
                }
            }
        }

        {
            let mut st = self.state.lock().expect("disk cache mutex poisoned");
            st.entries.clear();
            st.url_variants.clear();
            st.hot_cache.clear();
            st.total_body_bytes = 0;
            st.total_bytecode_bytes = 0;
            for rec in recovered {
                st.insert_record(rec);
            }
            st.last_compacted_at = now;
        }

        self.flush_index()?;
        Ok(report)
    }

    /// Verifies CRC-32 integrity of all indexed entries and detects orphan files.
    pub fn verify_integrity(&self) -> IntegrityReport {
        let mut report = IntegrityReport::default();
        let indexed: Vec<(u64, u32)> = {
            let st = self.state.lock().expect("disk cache mutex poisoned");
            st.entries
                .values()
                .map(|r| (r.entry_id, r.entry_crc32))
                .collect()
        };
        report.total_indexed = indexed.len();

        let mut expected_files = HashSet::new();
        for (eid, expected_crc) in indexed {
            let fname = entry_filename(eid);
            expected_files.insert(fname.clone());
            let path = self.entries_dir.join(&fname);
            if !path.exists() {
                report.missing_files.push(eid);
                continue;
            }
            match fs::read(&path) {
                Ok(data) => {
                    match DiskEntryFile::decode(
                        &data,
                        true,
                        self.config.max_entry_bytes,
                        self.config.max_bytecode_bytes,
                    ) {
                        Ok((_, actual_crc)) if actual_crc == expected_crc => {
                            report.valid_entries += 1;
                        }
                        _ => {
                            report.corrupt_entries.push(eid);
                        }
                    }
                }
                Err(_) => {
                    report.missing_files.push(eid);
                }
            }
        }

        if let Ok(read_dir) = fs::read_dir(&self.entries_dir) {
            for dir_entry in read_dir.flatten() {
                let fname = dir_entry.file_name();
                if let Some(name) = fname.to_str()
                    && name.ends_with(".nhte")
                    && !expected_files.contains(name)
                {
                    report.orphan_files.push(name.to_string());
                }
            }
        }

        report
    }

    /// Returns a snapshot of cache telemetry counters and current byte usage.
    pub fn stats(&self) -> DiskCacheStats {
        let st = self.state.lock().expect("disk cache mutex poisoned");
        let mut s = st.stats;
        s.total_entries = st.entries.len();
        s.total_body_bytes = st.total_body_bytes;
        s.total_bytecode_bytes = st.total_bytecode_bytes;
        s
    }

    /// Returns summaries of all indexed entries.
    pub fn entries_snapshot(&self) -> Vec<EntrySummary> {
        let st = self.state.lock().expect("disk cache mutex poisoned");
        let mut out: Vec<EntrySummary> = st.entries.values().map(|r| r.to_summary()).collect();
        out.sort_by_key(|e| e.entry_id);
        out
    }

    /// Returns `true` if at least one variant of `url` is currently indexed.
    pub fn contains_url(&self, url: &str) -> bool {
        let st = self.state.lock().expect("disk cache mutex poisoned");
        st.url_variants.contains_key(url)
    }

    /// Returns the number of entries currently in the index.
    pub fn len(&self) -> usize {
        self.state.lock().expect("disk cache mutex poisoned").entries.len()
    }

    /// Returns `true` if the cache index is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drops the L1 in-memory hot cache without touching disk (useful for testing disk reads).
    pub fn clear_hot_cache(&self) {
        let mut st = self.state.lock().expect("disk cache mutex poisoned");
        st.hot_cache.clear();
    }
}

impl Drop for DiskResourceCache {
    fn drop(&mut self) {
        if let Ok(st) = self.state.try_lock()
            && st.dirty
        {
            let mut records: Vec<&IndexEntryRecord> = st.entries.values().collect();
            records.sort_by_key(|r| r.entry_id);
            let bytes = encode_index_file(
                &records,
                st.total_body_bytes,
                st.total_bytecode_bytes,
                st.tick,
                st.created_at,
                st.last_compacted_at,
            );
            let _ = atomic_write_file(&self.index_path, &bytes, self.config.sync_on_write);
        }
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_standard_check_vector() {
        assert_eq!(Crc32::checksum(b"123456789"), 0xCBF4_3926);
        assert_eq!(Crc32::checksum(b""), 0x0000_0000);
    }

    #[test]
    fn sha256_nist_vectors() {
        let h_empty = ContentHash::of(b"");
        assert_eq!(
            h_empty.to_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let h_abc = ContentHash::of(b"abc");
        assert_eq!(
            h_abc.to_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(ContentHash::from_hex(&h_abc.to_hex()), Some(h_abc));
    }

    #[test]
    fn http_date_parsing_and_formatting_roundtrip() {
        let ts = parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT").unwrap();
        assert_eq!(ts, 784_111_777);
        assert_eq!(format_http_date(ts), "Sun, 06 Nov 1994 08:49:37 GMT");

        // RFC 850
        let ts850 = parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT").unwrap();
        assert_eq!(ts850, 784_111_777);

        // asctime
        let ts_asc = parse_http_date("Sun Nov  6 08:49:37 1994").unwrap();
        assert_eq!(ts_asc, 784_111_777);
    }

    #[test]
    fn cache_control_and_vary_parsing() {
        let cc = CacheControl::parse("public, max-age=3600, stale-while-revalidate=60, immutable");
        assert!(cc.public);
        assert_eq!(cc.max_age, Some(3600));
        assert_eq!(cc.stale_while_revalidate, Some(60));
        assert!(cc.immutable);

        assert_eq!(parse_vary_fields(Some("*")), None);
        let vk1 = compute_vary_key(
            Some("Accept-Encoding, Accept-Language"),
            &[("accept-language", "en-US"), ("Accept-Encoding", "gzip")],
        )
        .unwrap();
        let vk2 = compute_vary_key(
            Some("accept-language, accept-encoding"),
            &[("Accept-Encoding", "gzip"), ("Accept-Language", "en-US")],
        )
        .unwrap();
        assert_eq!(vk1, vk2);
    }
}
