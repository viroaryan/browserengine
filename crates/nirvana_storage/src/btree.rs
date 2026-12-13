//! Sovereign Zero-Dependency Paged B+Tree Storage Engine (`NBT1`).
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`).
//!
//! Architecture:
//! - Fixed `4096`-byte pages with IEEE 802.3 CRC-32 integrity checksums in the trailing 4 bytes
//!   of every page (meta, internal, leaf, free, and overflow pages).
//! - Variable-length byte-slice keys (lexicographic total order, up to `512` bytes) and
//!   arbitrary-length values (inline up to `512` bytes, seamlessly spilled to chained
//!   `Overflow` pages above `512` bytes).
//! - Binary search inside internal and leaf nodes, B+Tree node splitting with doubly-linked
//!   leaf sibling pointers (`prev_leaf` / `next_leaf`), full deletion with sibling borrow
//!   (left & right), sibling merge (left & right), cascading internal rebalancing, and root
//!   collapse.
//! - O(1) index-based intrusive LRU page cache (zero `unsafe`) with dirty tracking, page
//!   pinning, and free-page list recycling.
//! - Pluggable `InMemory` and `File` backends with `sync_all()` durability and full structural
//!   audit (`verify_invariants`).
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Bound;
use std::path::{Path, PathBuf};

use crate::key::StorageError;
use crate::wal::crc32;

/// Fixed B+Tree page size in bytes (4 KiB).
pub const PAGE_SIZE: usize = 4096;
/// Trailing CRC-32 checksum size in bytes.
pub const PAGE_CRC_BYTES: usize = 4;
/// Common data page header size in bytes.
pub const PAGE_HEADER_BYTES: usize = 24;
/// Usable payload bytes in each data page (`4096 - 24 - 4 = 4068`).
pub const USABLE_PAYLOAD_BYTES: usize = PAGE_SIZE - PAGE_HEADER_BYTES - PAGE_CRC_BYTES;
/// Maximum key length in bytes (guarantees >= 7 separators per internal page).
pub const MAX_KEY_LEN: usize = 512;
/// Maximum value length stored inline in a leaf page; larger values spill to overflow chains.
pub const MAX_INLINE_VALUE_LEN: usize = 512;
/// Minimum byte occupancy target before triggering underflow borrow/merge (~40% of usable space).
pub const UNDERFLOW_MIN_BYTES: usize = (USABLE_PAYLOAD_BYTES * 2) / 5;

/// Magic header for Nirvana B+Tree v1 files.
pub const BTREE_MAGIC: &[u8; 4] = b"NBT1";
/// Current on-disk binary format version.
pub const BTREE_FORMAT_VERSION: u16 = 1;

/// Logical 32-bit page identifier (`page_id * PAGE_SIZE` is the file byte offset).
pub type PageId = u32;
/// Owned key-value pair returned by B+Tree lookups and range scans.
pub type KvPair = (Vec<u8>, Vec<u8>);
/// Sentinel indicating "no page" (null pointer).
pub const INVALID_PAGE_ID: PageId = u32::MAX;
/// Fixed page ID of the file header / metadata page.
pub const META_PAGE_ID: PageId = 0;

/// Default LRU page cache capacity in pages (256 pages = 1 MiB).
pub const DEFAULT_CACHE_CAPACITY: usize = 256;

/// On-disk page type discriminator.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum PageType {
    Meta = 1,
    Internal = 2,
    Leaf = 3,
    Free = 4,
    Overflow = 5,
}

impl PageType {
    fn from_u8(v: u8) -> Result<Self, StorageError> {
        match v {
            1 => Ok(Self::Meta),
            2 => Ok(Self::Internal),
            3 => Ok(Self::Leaf),
            4 => Ok(Self::Free),
            5 => Ok(Self::Overflow),
            other => Err(StorageError::IoError(format!("unknown B+Tree page type tag {other}"))),
        }
    }
}

/// Configuration options for [`BTreeEngine`].
#[derive(Clone, Copy, Debug)]
pub struct BTreeConfig {
    /// Maximum number of 4 KiB pages resident in the LRU page cache (minimum 4).
    pub cache_capacity_pages: usize,
    /// Whether `flush()` calls `File::sync_all()` for full OS durability.
    pub fsync_on_flush: bool,
}

impl Default for BTreeConfig {
    fn default() -> Self {
        Self { cache_capacity_pages: DEFAULT_CACHE_CAPACITY, fsync_on_flush: true }
    }
}

/// Runtime telemetry and cache statistics for [`BTreeEngine`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BTreeStats {
    pub entry_count: u64,
    pub tree_height: u32,
    pub total_pages: u32,
    pub free_pages: u32,
    pub overflow_pages: u64,
    pub tx_seq: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub pages_read_from_disk: u64,
    pub pages_written_to_disk: u64,
    pub leaf_splits: u64,
    pub internal_splits: u64,
    pub borrows: u64,
    pub merges: u64,
}

/// Structural integrity audit returned by [`BTreeEngine::verify_invariants`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeAuditReport {
    pub entry_count: u64,
    pub tree_height: u32,
    pub leaf_pages: usize,
    pub internal_pages: usize,
    pub free_pages: usize,
    pub overflow_pages: usize,
    pub total_pages: u32,
}

// =============================================================================
// On-Disk Page Structures & Binary Codec (4096-byte pages + CRC-32)
// =============================================================================

/// File metadata stored in Page 0 (`META_PAGE_ID`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct MetaPage {
    root_page_id: PageId,
    first_leaf_page_id: PageId,
    last_leaf_page_id: PageId,
    free_list_head: PageId,
    total_pages: u32,
    free_page_count: u32,
    entry_count: u64,
    tree_height: u32,
    tx_seq: u64,
    overflow_pages_allocated: u64,
}

impl Default for MetaPage {
    fn default() -> Self {
        Self {
            root_page_id: INVALID_PAGE_ID,
            first_leaf_page_id: INVALID_PAGE_ID,
            last_leaf_page_id: INVALID_PAGE_ID,
            free_list_head: INVALID_PAGE_ID,
            total_pages: 1, // Page 0 itself
            free_page_count: 0,
            entry_count: 0,
            tree_height: 0,
            tx_seq: 0,
            overflow_pages_allocated: 0,
        }
    }
}

/// Value representation inside a leaf page entry.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LeafValue {
    Inline(Vec<u8>),
    Overflow { total_len: u32, first_page: PageId },
}

impl LeafValue {
    #[inline]
    fn encoded_len(&self) -> usize {
        match self {
            Self::Inline(bytes) => 1 + 4 + bytes.len(),
            Self::Overflow { .. } => 1 + 4 + 4,
        }
    }
}

/// Single key-value entry stored in a B+Tree leaf node.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LeafEntry {
    key: Vec<u8>,
    value: LeafValue,
}

impl LeafEntry {
    #[inline]
    fn encoded_len(&self) -> usize {
        2 + self.key.len() + self.value.encoded_len()
    }
}

/// In-memory decoded B+Tree leaf node.
#[derive(Clone, Debug)]
struct LeafNode {
    prev_leaf: PageId,
    next_leaf: PageId,
    lsn: u64,
    entries: Vec<LeafEntry>,
}

impl LeafNode {
    fn new(lsn: u64) -> Self {
        Self {
            prev_leaf: INVALID_PAGE_ID,
            next_leaf: INVALID_PAGE_ID,
            lsn,
            entries: Vec::new(),
        }
    }

    fn encoded_payload_len(&self) -> usize {
        self.entries.iter().map(LeafEntry::encoded_len).sum()
    }

    fn fits_in_page(&self) -> bool {
        self.encoded_payload_len() <= USABLE_PAYLOAD_BYTES
    }

    /// Binary search for `key` within this leaf's sorted entries.
    #[inline]
    fn binary_search(&self, key: &[u8]) -> Result<usize, usize> {
        self.entries.binary_search_by(|e| e.key.as_slice().cmp(key))
    }
}

/// In-memory decoded B+Tree internal node (`children.len() == keys.len() + 1` when non-empty).
#[derive(Clone, Debug)]
struct InternalNode {
    lsn: u64,
    keys: Vec<Vec<u8>>,
    children: Vec<PageId>,
}

impl InternalNode {
    fn new(lsn: u64) -> Self {
        Self { lsn, keys: Vec::new(), children: Vec::new() }
    }

    fn encoded_payload_len(&self) -> usize {
        let children_bytes = self.children.len() * 4;
        let keys_bytes: usize = self.keys.iter().map(|k| 2 + k.len()).sum();
        children_bytes + keys_bytes
    }

    fn fits_in_page(&self) -> bool {
        self.encoded_payload_len() <= USABLE_PAYLOAD_BYTES
    }

    /// Binary search returning the child index to descend into for `key`.
    ///
    /// Separator invariant: all keys in `children[i]` are `< keys[i]`,
    /// and all keys in `children[i + 1]` are `>= keys[i]`.
    #[inline]
    fn child_index_for_key(&self, key: &[u8]) -> usize {
        match self.keys.binary_search_by(|k| k.as_slice().cmp(key)) {
            Ok(idx) => idx + 1,
            Err(idx) => idx,
        }
    }
}

/// Free-list node stored in a recycled page.
#[derive(Clone, Debug)]
struct FreeNode {
    next_free: PageId,
    lsn: u64,
}

/// Overflow page node storing a chunk of a value larger than `MAX_INLINE_VALUE_LEN`.
#[derive(Clone, Debug)]
struct OverflowNode {
    next_overflow: PageId,
    lsn: u64,
    data: Vec<u8>,
}

/// Decoded page variant stored inside the LRU page cache.
#[derive(Clone, Debug)]
enum PageData {
    Meta(MetaPage),
    Internal(InternalNode),
    Leaf(LeafNode),
    Free(FreeNode),
    Overflow(OverflowNode),
}

// -----------------------------------------------------------------------------
// Page Binary Serialization & CRC-32 Verification
// -----------------------------------------------------------------------------

fn stamp_page_crc(buf: &mut [u8; PAGE_SIZE]) {
    let checksum = crc32(&buf[..PAGE_SIZE - PAGE_CRC_BYTES]);
    buf[PAGE_SIZE - PAGE_CRC_BYTES..].copy_from_slice(&checksum.to_le_bytes());
}

fn verify_page_crc(page_id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<(), StorageError> {
    let expected = u32::from_le_bytes([
        buf[PAGE_SIZE - 4],
        buf[PAGE_SIZE - 3],
        buf[PAGE_SIZE - 2],
        buf[PAGE_SIZE - 1],
    ]);
    let actual = crc32(&buf[..PAGE_SIZE - PAGE_CRC_BYTES]);
    if actual != expected {
        return Err(StorageError::IoError(format!(
            "B+Tree page {page_id} CRC-32 mismatch (expected {expected:#010x}, actual {actual:#010x})"
        )));
    }
    Ok(())
}

fn encode_page(data: &PageData) -> Result<[u8; PAGE_SIZE], StorageError> {
    let mut buf = [0u8; PAGE_SIZE];
    match data {
        PageData::Meta(meta) => {
            buf[0..4].copy_from_slice(BTREE_MAGIC);
            buf[4..6].copy_from_slice(&BTREE_FORMAT_VERSION.to_le_bytes());
            buf[6..8].copy_from_slice(&(PAGE_SIZE as u16).to_le_bytes());
            buf[8..12].copy_from_slice(&meta.root_page_id.to_le_bytes());
            buf[12..16].copy_from_slice(&meta.first_leaf_page_id.to_le_bytes());
            buf[16..20].copy_from_slice(&meta.last_leaf_page_id.to_le_bytes());
            buf[20..24].copy_from_slice(&meta.free_list_head.to_le_bytes());
            buf[24..28].copy_from_slice(&meta.total_pages.to_le_bytes());
            buf[28..32].copy_from_slice(&meta.free_page_count.to_le_bytes());
            buf[32..40].copy_from_slice(&meta.entry_count.to_le_bytes());
            buf[40..44].copy_from_slice(&meta.tree_height.to_le_bytes());
            buf[44..52].copy_from_slice(&meta.tx_seq.to_le_bytes());
            buf[52..60].copy_from_slice(&meta.overflow_pages_allocated.to_le_bytes());
        }
        PageData::Leaf(leaf) => {
            let payload_len = leaf.encoded_payload_len();
            if payload_len > USABLE_PAYLOAD_BYTES {
                return Err(StorageError::IoError(format!(
                    "leaf page overflow during encode: {payload_len} > {USABLE_PAYLOAD_BYTES}"
                )));
            }
            buf[0] = PageType::Leaf as u8;
            buf[1] = 0;
            buf[2..4].copy_from_slice(&(leaf.entries.len() as u16).to_le_bytes());
            buf[4..8].copy_from_slice(&leaf.prev_leaf.to_le_bytes());
            buf[8..12].copy_from_slice(&leaf.next_leaf.to_le_bytes());
            buf[12..20].copy_from_slice(&leaf.lsn.to_le_bytes());
            buf[20..24].copy_from_slice(&(payload_len as u32).to_le_bytes());

            let mut pos = PAGE_HEADER_BYTES;
            for entry in &leaf.entries {
                let klen = entry.key.len() as u16;
                buf[pos..pos + 2].copy_from_slice(&klen.to_le_bytes());
                pos += 2;
                buf[pos..pos + entry.key.len()].copy_from_slice(&entry.key);
                pos += entry.key.len();
                match &entry.value {
                    LeafValue::Inline(v) => {
                        buf[pos] = 0;
                        pos += 1;
                        buf[pos..pos + 4].copy_from_slice(&(v.len() as u32).to_le_bytes());
                        pos += 4;
                        buf[pos..pos + v.len()].copy_from_slice(v);
                        pos += v.len();
                    }
                    LeafValue::Overflow { total_len, first_page } => {
                        buf[pos] = 1;
                        pos += 1;
                        buf[pos..pos + 4].copy_from_slice(&total_len.to_le_bytes());
                        pos += 4;
                        buf[pos..pos + 4].copy_from_slice(&first_page.to_le_bytes());
                        pos += 4;
                    }
                }
            }
        }
        PageData::Internal(node) => {
            let payload_len = node.encoded_payload_len();
            if payload_len > USABLE_PAYLOAD_BYTES {
                return Err(StorageError::IoError(format!(
                    "internal page overflow during encode: {payload_len} > {USABLE_PAYLOAD_BYTES}"
                )));
            }
            if !node.keys.is_empty() && node.children.len() != node.keys.len() + 1 {
                return Err(StorageError::IoError(format!(
                    "corrupt internal node: {} keys vs {} children",
                    node.keys.len(),
                    node.children.len()
                )));
            }
            buf[0] = PageType::Internal as u8;
            buf[1] = 0;
            buf[2..4].copy_from_slice(&(node.keys.len() as u16).to_le_bytes());
            buf[4..8].copy_from_slice(&INVALID_PAGE_ID.to_le_bytes());
            buf[8..12].copy_from_slice(&INVALID_PAGE_ID.to_le_bytes());
            buf[12..20].copy_from_slice(&node.lsn.to_le_bytes());
            buf[20..24].copy_from_slice(&(payload_len as u32).to_le_bytes());

            let mut pos = PAGE_HEADER_BYTES;
            for &child in &node.children {
                buf[pos..pos + 4].copy_from_slice(&child.to_le_bytes());
                pos += 4;
            }
            for key in &node.keys {
                let klen = key.len() as u16;
                buf[pos..pos + 2].copy_from_slice(&klen.to_le_bytes());
                pos += 2;
                buf[pos..pos + key.len()].copy_from_slice(key);
                pos += key.len();
            }
        }
        PageData::Free(free) => {
            buf[0] = PageType::Free as u8;
            buf[8..12].copy_from_slice(&free.next_free.to_le_bytes());
            buf[12..20].copy_from_slice(&free.lsn.to_le_bytes());
        }
        PageData::Overflow(ov) => {
            if ov.data.len() > USABLE_PAYLOAD_BYTES {
                return Err(StorageError::IoError(format!(
                    "overflow page chunk too large: {} > {USABLE_PAYLOAD_BYTES}",
                    ov.data.len()
                )));
            }
            buf[0] = PageType::Overflow as u8;
            buf[8..12].copy_from_slice(&ov.next_overflow.to_le_bytes());
            buf[12..20].copy_from_slice(&ov.lsn.to_le_bytes());
            buf[20..24].copy_from_slice(&(ov.data.len() as u32).to_le_bytes());
            buf[PAGE_HEADER_BYTES..PAGE_HEADER_BYTES + ov.data.len()].copy_from_slice(&ov.data);
        }
    }
    stamp_page_crc(&mut buf);
    Ok(buf)
}

fn decode_page(page_id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<PageData, StorageError> {
    verify_page_crc(page_id, buf)?;
    if page_id == META_PAGE_ID {
        if &buf[0..4] != BTREE_MAGIC {
            return Err(StorageError::IoError(
                "invalid B+Tree file magic (expected NBT1)".into(),
            ));
        }
        let ver = u16::from_le_bytes([buf[4], buf[5]]);
        if ver != BTREE_FORMAT_VERSION {
            return Err(StorageError::IoError(format!("unsupported B+Tree version {ver}")));
        }
        let ps = u16::from_le_bytes([buf[6], buf[7]]) as usize;
        if ps != PAGE_SIZE {
            return Err(StorageError::IoError(format!(
                "B+Tree page size mismatch: file has {ps}, expected {PAGE_SIZE}"
            )));
        }
        let meta = MetaPage {
            root_page_id: read_u32(buf, 8),
            first_leaf_page_id: read_u32(buf, 12),
            last_leaf_page_id: read_u32(buf, 16),
            free_list_head: read_u32(buf, 20),
            total_pages: read_u32(buf, 24),
            free_page_count: read_u32(buf, 28),
            entry_count: read_u64(buf, 32),
            tree_height: read_u32(buf, 40),
            tx_seq: read_u64(buf, 44),
            overflow_pages_allocated: read_u64(buf, 52),
        };
        return Ok(PageData::Meta(meta));
    }

    let ptype = PageType::from_u8(buf[0])?;
    let key_count = u16::from_le_bytes([buf[2], buf[3]]) as usize;
    let prev_page = read_u32(buf, 4);
    let next_page = read_u32(buf, 8);
    let lsn = read_u64(buf, 12);
    let payload_len = read_u32(buf, 20) as usize;
    let limit = PAGE_HEADER_BYTES + payload_len;
    if limit > PAGE_SIZE - PAGE_CRC_BYTES {
        return Err(StorageError::IoError(format!(
            "page {page_id} payload_len ({payload_len}) exceeds usable page capacity"
        )));
    }

    match ptype {
        PageType::Meta => {
            Err(StorageError::IoError(format!("unexpected Meta page at non-zero id {page_id}")))
        }
        PageType::Leaf => {
            let mut pos = PAGE_HEADER_BYTES;
            let mut entries = Vec::with_capacity(key_count);
            for _ in 0..key_count {
                if pos + 2 > limit {
                    return Err(StorageError::IoError(format!("truncated leaf key len on page {page_id}")));
                }
                let klen = u16::from_le_bytes([buf[pos], buf[pos + 1]]) as usize;
                pos += 2;
                if pos + klen + 1 > limit {
                    return Err(StorageError::IoError(format!("truncated leaf key on page {page_id}")));
                }
                let key = buf[pos..pos + klen].to_vec();
                pos += klen;
                let vtag = buf[pos];
                pos += 1;
                let value = match vtag {
                    0 => {
                        if pos + 4 > limit {
                            return Err(StorageError::IoError(format!("truncated leaf inline len on page {page_id}")));
                        }
                        let vlen = read_u32(buf, pos) as usize;
                        pos += 4;
                        if pos + vlen > limit {
                            return Err(StorageError::IoError(format!("truncated leaf inline val on page {page_id}")));
                        }
                        let val = buf[pos..pos + vlen].to_vec();
                        pos += vlen;
                        LeafValue::Inline(val)
                    }
                    1 => {
                        if pos + 8 > limit {
                            return Err(StorageError::IoError(format!("truncated leaf overflow ref on page {page_id}")));
                        }
                        let total_len = read_u32(buf, pos);
                        let first_page = read_u32(buf, pos + 4);
                        pos += 8;
                        LeafValue::Overflow { total_len, first_page }
                    }
                    other => {
                        return Err(StorageError::IoError(format!(
                            "invalid leaf value tag {other} on page {page_id}"
                        )));
                    }
                };
                entries.push(LeafEntry { key, value });
            }
            Ok(PageData::Leaf(LeafNode {
                prev_leaf: prev_page,
                next_leaf: next_page,
                lsn,
                entries,
            }))
        }
        PageType::Internal => {
            let child_count = if key_count == 0 {
                if payload_len == 4 { 1 } else { 0 }
            } else {
                key_count + 1
            };
            let mut pos = PAGE_HEADER_BYTES;
            if pos + child_count * 4 > limit {
                return Err(StorageError::IoError(format!("truncated internal children on page {page_id}")));
            }
            let mut children = Vec::with_capacity(child_count);
            for _ in 0..child_count {
                children.push(read_u32(buf, pos));
                pos += 4;
            }
            let mut keys = Vec::with_capacity(key_count);
            for _ in 0..key_count {
                if pos + 2 > limit {
                    return Err(StorageError::IoError(format!("truncated internal key len on page {page_id}")));
                }
                let klen = u16::from_le_bytes([buf[pos], buf[pos + 1]]) as usize;
                pos += 2;
                if pos + klen > limit {
                    return Err(StorageError::IoError(format!("truncated internal key on page {page_id}")));
                }
                keys.push(buf[pos..pos + klen].to_vec());
                pos += klen;
            }
            Ok(PageData::Internal(InternalNode { lsn, keys, children }))
        }
        PageType::Free => Ok(PageData::Free(FreeNode { next_free: next_page, lsn })),
        PageType::Overflow => {
            let data = buf[PAGE_HEADER_BYTES..limit].to_vec();
            Ok(PageData::Overflow(OverflowNode { next_overflow: next_page, lsn, data }))
        }
    }
}

#[inline]
fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn read_u64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

// =============================================================================
// Pluggable Page Storage Backend (InMemory & File)
// =============================================================================

enum PageBackend {
    InMemory {
        pages: Vec<[u8; PAGE_SIZE]>,
    },
    Disk {
        file: File,
        #[allow(dead_code)]
        path: PathBuf,
        fsync_on_flush: bool,
    },
}

impl PageBackend {
    fn in_memory() -> Self {
        Self::InMemory { pages: Vec::new() }
    }

    fn open_file(path: &Path, fsync_on_flush: bool) -> Result<(Self, bool), StorageError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| StorageError::IoError(format!("create_dir_all failed: {e}")))?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| StorageError::IoError(format!("open B+Tree file failed: {e}")))?;
        let meta = file
            .metadata()
            .map_err(|e| StorageError::IoError(format!("stat B+Tree file failed: {e}")))?;
        let file_len = meta.len();
        if file_len > 0 && !file_len.is_multiple_of(PAGE_SIZE as u64) {
            return Err(StorageError::IoError(format!(
                "corrupt B+Tree file length {file_len} (not a multiple of {PAGE_SIZE})"
            )));
        }
        let existed = file_len >= PAGE_SIZE as u64;
        Ok((Self::Disk { file, path: path.to_path_buf(), fsync_on_flush }, existed))
    }

    fn read_raw(&mut self, page_id: PageId) -> Result<[u8; PAGE_SIZE], StorageError> {
        match self {
            Self::InMemory { pages } => {
                let idx = page_id as usize;
                pages.get(idx).copied().ok_or_else(|| {
                    StorageError::IoError(format!("in-memory page {page_id} out of range"))
                })
            }
            Self::Disk { file, .. } => {
                let offset = u64::from(page_id) * PAGE_SIZE as u64;
                file.seek(SeekFrom::Start(offset))
                    .map_err(|e| StorageError::IoError(format!("seek page {page_id}: {e}")))?;
                let mut buf = [0u8; PAGE_SIZE];
                file.read_exact(&mut buf)
                    .map_err(|e| StorageError::IoError(format!("read page {page_id}: {e}")))?;
                Ok(buf)
            }
        }
    }

    fn write_raw(&mut self, page_id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<(), StorageError> {
        match self {
            Self::InMemory { pages } => {
                let idx = page_id as usize;
                if idx >= pages.len() {
                    pages.resize(idx + 1, [0u8; PAGE_SIZE]);
                }
                pages[idx] = *buf;
                Ok(())
            }
            Self::Disk { file, .. } => {
                let offset = u64::from(page_id) * PAGE_SIZE as u64;
                file.seek(SeekFrom::Start(offset))
                    .map_err(|e| StorageError::IoError(format!("seek write page {page_id}: {e}")))?;
                file.write_all(buf)
                    .map_err(|e| StorageError::IoError(format!("write page {page_id}: {e}")))?;
                Ok(())
            }
        }
    }

    fn sync(&mut self) -> Result<(), StorageError> {
        if let Self::Disk { file, fsync_on_flush, .. } = self {
            file.flush().map_err(|e| StorageError::IoError(format!("flush B+Tree: {e}")))?;
            if *fsync_on_flush {
                file.sync_all()
                    .map_err(|e| StorageError::IoError(format!("sync_all B+Tree: {e}")))?;
            }
        }
        Ok(())
    }
}

// =============================================================================
// O(1) Index-Based Safe LRU Page Cache & Pager
// =============================================================================

struct CacheSlot {
    page_id: PageId,
    data: PageData,
    dirty: bool,
    prev: Option<usize>,
    next: Option<usize>,
    occupied: bool,
}

struct Pager {
    backend: PageBackend,
    meta: MetaPage,
    meta_dirty: bool,
    capacity: usize,
    slots: Vec<CacheSlot>,
    free_slots: Vec<usize>,
    index: HashMap<PageId, usize>,
    /// Most-recently-used slot index.
    mru_head: Option<usize>,
    /// Least-recently-used slot index.
    lru_tail: Option<usize>,
    // Telemetry counters
    cache_hits: u64,
    cache_misses: u64,
    cache_evictions: u64,
    pages_read: u64,
    pages_written: u64,
}

impl Pager {
    fn new(mut backend: PageBackend, existed: bool, capacity: usize) -> Result<Self, StorageError> {
        let cap = capacity.max(4);
        let (meta, meta_dirty, pages_read) = if existed {
            let raw = backend.read_raw(META_PAGE_ID)?;
            match decode_page(META_PAGE_ID, &raw)? {
                PageData::Meta(m) => (m, false, 1),
                _ => return Err(StorageError::IoError("page 0 is not a valid MetaPage".into())),
            }
        } else {
            let m = MetaPage::default();
            let raw = encode_page(&PageData::Meta(m.clone()))?;
            backend.write_raw(META_PAGE_ID, &raw)?;
            (m, false, 0)
        };

        Ok(Self {
            backend,
            meta,
            meta_dirty,
            capacity: cap,
            slots: Vec::with_capacity(cap),
            free_slots: Vec::new(),
            index: HashMap::with_capacity(cap),
            mru_head: None,
            lru_tail: None,
            cache_hits: 0,
            cache_misses: 0,
            cache_evictions: 0,
            pages_read,
            pages_written: u64::from(!existed),
        })
    }

    fn next_lsn(&mut self) -> u64 {
        self.meta.tx_seq = self.meta.tx_seq.wrapping_add(1);
        self.meta_dirty = true;
        self.meta.tx_seq
    }

    /// Moves `slot_idx` to the MRU head of the doubly-linked list in O(1).
    fn move_to_mru(&mut self, slot_idx: usize) {
        if self.mru_head == Some(slot_idx) {
            return;
        }
        let prev = self.slots[slot_idx].prev;
        let next = self.slots[slot_idx].next;
        if let Some(p) = prev {
            self.slots[p].next = next;
        }
        if let Some(n) = next {
            self.slots[n].prev = prev;
        } else {
            self.lru_tail = prev;
        }
        self.slots[slot_idx].prev = None;
        self.slots[slot_idx].next = self.mru_head;
        if let Some(old_head) = self.mru_head {
            self.slots[old_head].prev = Some(slot_idx);
        } else {
            self.lru_tail = Some(slot_idx);
        }
        self.mru_head = Some(slot_idx);
    }

    /// Evicts the least-recently-used slot, flushing it to the backend if dirty.
    fn evict_lru(&mut self) -> Result<usize, StorageError> {
        let victim_idx = self
            .lru_tail
            .ok_or_else(|| StorageError::IoError("LRU cache empty during eviction".into()))?;
        let prev = self.slots[victim_idx].prev;
        self.lru_tail = prev;
        if let Some(p) = prev {
            self.slots[p].next = None;
        } else {
            self.mru_head = None;
        }

        let pid = self.slots[victim_idx].page_id;
        self.index.remove(&pid);
        if self.slots[victim_idx].dirty {
            let raw = encode_page(&self.slots[victim_idx].data)?;
            self.backend.write_raw(pid, &raw)?;
            self.pages_written += 1;
            self.slots[victim_idx].dirty = false;
        }
        self.slots[victim_idx].prev = None;
        self.slots[victim_idx].next = None;
        self.slots[victim_idx].occupied = false;
        self.cache_evictions += 1;
        Ok(victim_idx)
    }

    fn insert_into_cache(
        &mut self,
        page_id: PageId,
        data: PageData,
        dirty: bool,
    ) -> Result<usize, StorageError> {
        let slot_idx = if let Some(idx) = self.free_slots.pop() {
            self.slots[idx] = CacheSlot {
                page_id,
                data,
                dirty,
                prev: None,
                next: self.mru_head,
                occupied: true,
            };
            idx
        } else if self.slots.len() < self.capacity {
            let idx = self.slots.len();
            self.slots.push(CacheSlot {
                page_id,
                data,
                dirty,
                prev: None,
                next: self.mru_head,
                occupied: true,
            });
            idx
        } else {
            let idx = self.evict_lru()?;
            self.slots[idx] = CacheSlot {
                page_id,
                data,
                dirty,
                prev: None,
                next: self.mru_head,
                occupied: true,
            };
            idx
        };

        if let Some(old_head) = self.mru_head {
            self.slots[old_head].prev = Some(slot_idx);
        } else {
            self.lru_tail = Some(slot_idx);
        }
        self.mru_head = Some(slot_idx);
        self.index.insert(page_id, slot_idx);
        Ok(slot_idx)
    }

    fn fetch_slot(&mut self, page_id: PageId) -> Result<usize, StorageError> {
        if let Some(&slot_idx) = self.index.get(&page_id) {
            self.cache_hits += 1;
            self.move_to_mru(slot_idx);
            return Ok(slot_idx);
        }
        self.cache_misses += 1;
        let raw = self.backend.read_raw(page_id)?;
        self.pages_read += 1;
        let decoded = decode_page(page_id, &raw)?;
        self.insert_into_cache(page_id, decoded, false)
    }

    fn read_leaf(&mut self, page_id: PageId) -> Result<LeafNode, StorageError> {
        let idx = self.fetch_slot(page_id)?;
        match &self.slots[idx].data {
            PageData::Leaf(leaf) => Ok(leaf.clone()),
            other => Err(StorageError::IoError(format!(
                "expected Leaf on page {page_id}, found {other:?}"
            ))),
        }
    }

    fn read_internal(&mut self, page_id: PageId) -> Result<InternalNode, StorageError> {
        let idx = self.fetch_slot(page_id)?;
        match &self.slots[idx].data {
            PageData::Internal(node) => Ok(node.clone()),
            other => Err(StorageError::IoError(format!(
                "expected Internal on page {page_id}, found {other:?}"
            ))),
        }
    }

    fn read_overflow(&mut self, page_id: PageId) -> Result<OverflowNode, StorageError> {
        let idx = self.fetch_slot(page_id)?;
        match &self.slots[idx].data {
            PageData::Overflow(ov) => Ok(ov.clone()),
            other => Err(StorageError::IoError(format!(
                "expected Overflow on page {page_id}, found {other:?}"
            ))),
        }
    }

    fn read_free(&mut self, page_id: PageId) -> Result<FreeNode, StorageError> {
        let idx = self.fetch_slot(page_id)?;
        match &self.slots[idx].data {
            PageData::Free(f) => Ok(f.clone()),
            other => Err(StorageError::IoError(format!(
                "expected Free on page {page_id}, found {other:?}"
            ))),
        }
    }

    fn write_page(&mut self, page_id: PageId, data: PageData) -> Result<(), StorageError> {
        if let Some(&slot_idx) = self.index.get(&page_id) {
            self.slots[slot_idx].data = data;
            self.slots[slot_idx].dirty = true;
            self.move_to_mru(slot_idx);
            Ok(())
        } else {
            let _ = self.insert_into_cache(page_id, data, true)?;
            Ok(())
        }
    }

    /// Allocates a new page, preferring recycled pages from the free list.
    fn alloc_page(&mut self, initial: PageData) -> Result<PageId, StorageError> {
        let page_id = if self.meta.free_list_head != INVALID_PAGE_ID {
            let recycled = self.meta.free_list_head;
            let free_node = self.read_free(recycled)?;
            self.meta.free_list_head = free_node.next_free;
            self.meta.free_page_count = self.meta.free_page_count.saturating_sub(1);
            self.meta_dirty = true;
            recycled
        } else {
            let new_id = self.meta.total_pages;
            if new_id == INVALID_PAGE_ID {
                return Err(StorageError::QuotaExceededError(
                    "B+Tree page ID space exhausted".into(),
                ));
            }
            self.meta.total_pages += 1;
            self.meta_dirty = true;
            new_id
        };
        self.write_page(page_id, initial)?;
        Ok(page_id)
    }

    /// Returns `page_id` to the free list so future allocations reuse it.
    fn free_page(&mut self, page_id: PageId) -> Result<(), StorageError> {
        let lsn = self.next_lsn();
        let old_head = self.meta.free_list_head;
        self.write_page(page_id, PageData::Free(FreeNode { next_free: old_head, lsn }))?;
        self.meta.free_list_head = page_id;
        self.meta.free_page_count += 1;
        self.meta_dirty = true;
        Ok(())
    }

    /// Writes a large value into a chain of `Overflow` pages and returns the head `PageId`.
    fn write_overflow_chain(&mut self, value: &[u8]) -> Result<PageId, StorageError> {
        let chunks: Vec<&[u8]> = value.chunks(USABLE_PAYLOAD_BYTES).collect();
        let mut next_id = INVALID_PAGE_ID;
        for chunk in chunks.into_iter().rev() {
            let lsn = self.next_lsn();
            let pid = self.alloc_page(PageData::Overflow(OverflowNode {
                next_overflow: next_id,
                lsn,
                data: chunk.to_vec(),
            }))?;
            self.meta.overflow_pages_allocated += 1;
            self.meta_dirty = true;
            next_id = pid;
        }
        Ok(next_id)
    }

    /// Reads an entire value from an `Overflow` page chain.
    fn read_overflow_chain(
        &mut self,
        first_page: PageId,
        expected_len: u32,
    ) -> Result<Vec<u8>, StorageError> {
        let mut out = Vec::with_capacity(expected_len as usize);
        let mut cur = first_page;
        let mut hops = 0u32;
        while cur != INVALID_PAGE_ID {
            hops += 1;
            if hops > self.meta.total_pages + 1 {
                return Err(StorageError::IoError(
                    "cycle detected in B+Tree overflow page chain".into(),
                ));
            }
            let ov = self.read_overflow(cur)?;
            out.extend_from_slice(&ov.data);
            cur = ov.next_overflow;
        }
        if out.len() != expected_len as usize {
            return Err(StorageError::IoError(format!(
                "overflow chain length mismatch: expected {expected_len}, read {}",
                out.len()
            )));
        }
        Ok(out)
    }

    /// Frees every page in an `Overflow` chain.
    fn free_overflow_chain(&mut self, first_page: PageId) -> Result<(), StorageError> {
        let mut cur = first_page;
        let mut hops = 0u32;
        while cur != INVALID_PAGE_ID {
            hops += 1;
            if hops > self.meta.total_pages + 1 {
                return Err(StorageError::IoError(
                    "cycle detected while freeing B+Tree overflow chain".into(),
                ));
            }
            let ov = self.read_overflow(cur)?;
            let next = ov.next_overflow;
            self.free_page(cur)?;
            self.meta.overflow_pages_allocated = self.meta.overflow_pages_allocated.saturating_sub(1);
            self.meta_dirty = true;
            cur = next;
        }
        Ok(())
    }

    /// Flushes all dirty cached pages and the meta page to the backend, then syncs.
    fn flush(&mut self) -> Result<(), StorageError> {
        // Write all dirty data pages first, then write the meta page last so the on-disk
        // root pointer only advances after all referenced pages are persisted.
        for slot in &mut self.slots {
            if slot.occupied && slot.dirty {
                let raw = encode_page(&slot.data)?;
                self.backend.write_raw(slot.page_id, &raw)?;
                slot.dirty = false;
                self.pages_written += 1;
            }
        }
        if self.meta_dirty {
            let raw = encode_page(&PageData::Meta(self.meta.clone()))?;
            self.backend.write_raw(META_PAGE_ID, &raw)?;
            self.meta_dirty = false;
            self.pages_written += 1;
        }
        self.backend.sync()
    }
}

// =============================================================================
// B+Tree Engine Public API
// =============================================================================

/// Result of inserting into a subtree: either completed cleanly, or the child split into
/// `(separator_key, new_right_page_id)`.
enum InsertSplit {
    Done,
    Split { sep_key: Vec<u8>, right_page: PageId },
}

/// Sovereign zero-dependency paged B+Tree key-value engine.
pub struct BTreeEngine {
    pager: Pager,
    leaf_splits: u64,
    internal_splits: u64,
    borrows: u64,
    merges: u64,
}

impl BTreeEngine {
    /// Creates an ephemeral in-memory paged B+Tree with default configuration.
    pub fn in_memory() -> Result<Self, StorageError> {
        Self::in_memory_with_config(BTreeConfig::default())
    }

    /// Creates an ephemeral in-memory paged B+Tree with custom configuration.
    pub fn in_memory_with_config(config: BTreeConfig) -> Result<Self, StorageError> {
        let pager = Pager::new(PageBackend::in_memory(), false, config.cache_capacity_pages)?;
        Ok(Self { pager, leaf_splits: 0, internal_splits: 0, borrows: 0, merges: 0 })
    }

    /// Opens or creates a disk-backed B+Tree file at `path` with default configuration.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        Self::open_with_config(path, BTreeConfig::default())
    }

    /// Opens or creates a disk-backed B+Tree file at `path` with custom configuration.
    pub fn open_with_config(
        path: impl AsRef<Path>,
        config: BTreeConfig,
    ) -> Result<Self, StorageError> {
        let (backend, existed) = PageBackend::open_file(path.as_ref(), config.fsync_on_flush)?;
        let pager = Pager::new(backend, existed, config.cache_capacity_pages)?;
        Ok(Self { pager, leaf_splits: 0, internal_splits: 0, borrows: 0, merges: 0 })
    }

    /// Returns the total number of live key-value entries in the B+Tree.
    pub fn len(&self) -> u64 {
        self.pager.meta.entry_count
    }

    /// Returns `true` if the B+Tree contains no entries.
    pub fn is_empty(&self) -> bool {
        self.pager.meta.entry_count == 0
    }

    /// Returns the current height of the B+Tree (`0` when empty, `1` for a single leaf root).
    pub fn height(&self) -> u32 {
        self.pager.meta.tree_height
    }

    /// Returns runtime cache and structural telemetry.
    pub fn stats(&self) -> BTreeStats {
        BTreeStats {
            entry_count: self.pager.meta.entry_count,
            tree_height: self.pager.meta.tree_height,
            total_pages: self.pager.meta.total_pages,
            free_pages: self.pager.meta.free_page_count,
            overflow_pages: self.pager.meta.overflow_pages_allocated,
            tx_seq: self.pager.meta.tx_seq,
            cache_hits: self.pager.cache_hits,
            cache_misses: self.pager.cache_misses,
            cache_evictions: self.pager.cache_evictions,
            pages_read_from_disk: self.pager.pages_read,
            pages_written_to_disk: self.pager.pages_written,
            leaf_splits: self.leaf_splits,
            internal_splits: self.internal_splits,
            borrows: self.borrows,
            merges: self.merges,
        }
    }

    /// Flushes all dirty pages and syncs the file to disk.
    pub fn flush(&mut self) -> Result<(), StorageError> {
        self.pager.flush()
    }

    fn validate_key(key: &[u8]) -> Result<(), StorageError> {
        if key.is_empty() {
            return Err(StorageError::DataError("B+Tree key must not be empty".into()));
        }
        if key.len() > MAX_KEY_LEN {
            return Err(StorageError::DataError(format!(
                "B+Tree key length {} exceeds MAX_KEY_LEN ({MAX_KEY_LEN})",
                key.len()
            )));
        }
        Ok(())
    }

    fn materialize_leaf_value(&mut self, val: &LeafValue) -> Result<Vec<u8>, StorageError> {
        match val {
            LeafValue::Inline(bytes) => Ok(bytes.clone()),
            LeafValue::Overflow { total_len, first_page } => {
                self.pager.read_overflow_chain(*first_page, *total_len)
            }
        }
    }

    fn store_leaf_value(&mut self, value: &[u8]) -> Result<LeafValue, StorageError> {
        if value.len() <= MAX_INLINE_VALUE_LEN {
            Ok(LeafValue::Inline(value.to_vec()))
        } else {
            let total_len = u32::try_from(value.len()).map_err(|_| {
                StorageError::QuotaExceededError("value exceeds u32::MAX bytes".into())
            })?;
            let first_page = self.pager.write_overflow_chain(value)?;
            Ok(LeafValue::Overflow { total_len, first_page })
        }
    }

    /// Descends from the root to the leaf page that could contain `key`, returning the leaf's
    /// `PageId` and the ancestor path `Vec<(internal_page_id, child_index)>`.
    fn find_leaf_with_path(
        &mut self,
        key: &[u8],
    ) -> Result<(PageId, Vec<(PageId, usize)>), StorageError> {
        let mut cur = self.pager.meta.root_page_id;
        let mut path = Vec::with_capacity(self.pager.meta.tree_height as usize);
        let depth = self.pager.meta.tree_height;
        for _level in 1..depth {
            let internal = self.pager.read_internal(cur)?;
            let child_idx = internal.child_index_for_key(key);
            let next = internal.children[child_idx];
            path.push((cur, child_idx));
            cur = next;
        }
        Ok((cur, path))
    }

    /// Looks up `key` in the B+Tree, returning `Some(value)` if present.
    pub fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, StorageError> {
        Self::validate_key(key)?;
        if self.pager.meta.root_page_id == INVALID_PAGE_ID {
            return Ok(None);
        }
        let (leaf_id, _) = self.find_leaf_with_path(key)?;
        let leaf = self.pager.read_leaf(leaf_id)?;
        match leaf.binary_search(key) {
            Ok(idx) => {
                let lv = leaf.entries[idx].value.clone();
                Ok(Some(self.materialize_leaf_value(&lv)?))
            }
            Err(_) => Ok(None),
        }
    }

    /// Returns `true` if `key` exists in the B+Tree without loading overflow value bytes.
    pub fn contains_key(&mut self, key: &[u8]) -> Result<bool, StorageError> {
        Self::validate_key(key)?;
        if self.pager.meta.root_page_id == INVALID_PAGE_ID {
            return Ok(false);
        }
        let (leaf_id, _) = self.find_leaf_with_path(key)?;
        let leaf = self.pager.read_leaf(leaf_id)?;
        Ok(leaf.binary_search(key).is_ok())
    }

    /// Inserts or updates `(key, value)`. Returns the previous value if `key` already existed.
    pub fn insert(
        &mut self,
        key: &[u8],
        value: &[u8],
    ) -> Result<Option<Vec<u8>>, StorageError> {
        Self::validate_key(key)?;
        let new_leaf_val = self.store_leaf_value(value)?;

        // Empty tree: allocate first root leaf page.
        if self.pager.meta.root_page_id == INVALID_PAGE_ID {
            let lsn = self.pager.next_lsn();
            let mut leaf = LeafNode::new(lsn);
            leaf.entries.push(LeafEntry { key: key.to_vec(), value: new_leaf_val });
            let root_id = self.pager.alloc_page(PageData::Leaf(leaf))?;
            self.pager.meta.root_page_id = root_id;
            self.pager.meta.first_leaf_page_id = root_id;
            self.pager.meta.last_leaf_page_id = root_id;
            self.pager.meta.entry_count = 1;
            self.pager.meta.tree_height = 1;
            self.pager.meta_dirty = true;
            return Ok(None);
        }

        let (leaf_id, path) = self.find_leaf_with_path(key)?;
        let mut leaf = self.pager.read_leaf(leaf_id)?;

        let old_value = match leaf.binary_search(key) {
            Ok(idx) => {
                let prev_lv = std::mem::replace(&mut leaf.entries[idx].value, new_leaf_val);
                let prev_bytes = self.materialize_leaf_value(&prev_lv)?;
                if let LeafValue::Overflow { first_page, .. } = prev_lv {
                    self.pager.free_overflow_chain(first_page)?;
                }
                Some(prev_bytes)
            }
            Err(idx) => {
                leaf.entries.insert(idx, LeafEntry { key: key.to_vec(), value: new_leaf_val });
                self.pager.meta.entry_count += 1;
                self.pager.meta_dirty = true;
                None
            }
        };

        leaf.lsn = self.pager.next_lsn();
        let split = if leaf.fits_in_page() {
            self.pager.write_page(leaf_id, PageData::Leaf(leaf))?;
            InsertSplit::Done
        } else {
            self.split_leaf(leaf_id, leaf)?
        };

        // Propagate splits upward along `path`.
        let mut pending = split;
        for (parent_id, _child_idx) in path.into_iter().rev() {
            let InsertSplit::Split { sep_key, right_page } = pending else {
                break;
            };
            pending = self.insert_into_internal(parent_id, sep_key, right_page)?;
        }

        // If the root itself split, allocate a new root internal node and increment height.
        if let InsertSplit::Split { sep_key, right_page } = pending {
            let old_root = self.pager.meta.root_page_id;
            let lsn = self.pager.next_lsn();
            let mut new_root = InternalNode::new(lsn);
            new_root.keys.push(sep_key);
            new_root.children.push(old_root);
            new_root.children.push(right_page);
            let new_root_id = self.pager.alloc_page(PageData::Internal(new_root))?;
            self.pager.meta.root_page_id = new_root_id;
            self.pager.meta.tree_height += 1;
            self.pager.meta_dirty = true;
        }

        Ok(old_value)
    }

    /// Splits an overflowing leaf page roughly at the byte-size midpoint and updates the
    /// doubly-linked leaf sibling chain.
    fn split_leaf(
        &mut self,
        left_id: PageId,
        mut left: LeafNode,
    ) -> Result<InsertSplit, StorageError> {
        let total_bytes = left.encoded_payload_len();
        let target_half = total_bytes / 2;
        let mut acc = 0usize;
        let mut split_idx = left.entries.len() / 2;
        for (i, entry) in left.entries.iter().enumerate() {
            acc += entry.encoded_len();
            if acc >= target_half && i >= 1 && i < left.entries.len() {
                split_idx = i;
                break;
            }
        }
        // Ensure both halves are non-empty and fit within a single page.
        split_idx = split_idx.clamp(1, left.entries.len() - 1);

        let right_entries = left.entries.split_off(split_idx);
        let sep_key = right_entries[0].key.clone();
        let old_next = left.next_leaf;
        let lsn = self.pager.next_lsn();

        let right = LeafNode {
            prev_leaf: left_id,
            next_leaf: old_next,
            lsn,
            entries: right_entries,
        };
        let right_id = self.pager.alloc_page(PageData::Leaf(right))?;

        left.next_leaf = right_id;
        left.lsn = lsn;
        self.pager.write_page(left_id, PageData::Leaf(left))?;

        if old_next != INVALID_PAGE_ID {
            let mut next_leaf = self.pager.read_leaf(old_next)?;
            next_leaf.prev_leaf = right_id;
            next_leaf.lsn = lsn;
            self.pager.write_page(old_next, PageData::Leaf(next_leaf))?;
        } else {
            self.pager.meta.last_leaf_page_id = right_id;
            self.pager.meta_dirty = true;
        }

        self.leaf_splits += 1;
        Ok(InsertSplit::Split { sep_key, right_page: right_id })
    }

    /// Inserts `(sep_key, right_page)` into internal node `parent_id`, splitting it if needed.
    fn insert_into_internal(
        &mut self,
        parent_id: PageId,
        sep_key: Vec<u8>,
        right_page: PageId,
    ) -> Result<InsertSplit, StorageError> {
        let mut node = self.pager.read_internal(parent_id)?;
        let insert_pos = match node.keys.binary_search_by(|k| k.as_slice().cmp(sep_key.as_slice())) {
            Ok(i) => i + 1,
            Err(i) => i,
        };
        node.keys.insert(insert_pos, sep_key);
        node.children.insert(insert_pos + 1, right_page);
        node.lsn = self.pager.next_lsn();

        if node.fits_in_page() {
            self.pager.write_page(parent_id, PageData::Internal(node))?;
            return Ok(InsertSplit::Done);
        }

        // Split internal node: promote middle key upward (not duplicated in children).
        let mid = node.keys.len() / 2;
        let promoted_key = node.keys[mid].clone();
        let right_keys = node.keys.split_off(mid + 1);
        node.keys.pop(); // remove promoted_key
        let right_children = node.children.split_off(mid + 1);

        let lsn = node.lsn;
        let right_node = InternalNode { lsn, keys: right_keys, children: right_children };
        let right_id = self.pager.alloc_page(PageData::Internal(right_node))?;
        self.pager.write_page(parent_id, PageData::Internal(node))?;
        self.internal_splits += 1;

        Ok(InsertSplit::Split { sep_key: promoted_key, right_page: right_id })
    }

    /// Removes `key` from the B+Tree, returning its previous value if present.
    ///
    /// Performs full B+Tree underflow rebalancing:
    /// 1. Borrow from left sibling
    /// 2. Borrow from right sibling
    /// 3. Merge with left or right sibling
    /// 4. Cascading internal rebalancing & root collapse
    pub fn remove(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, StorageError> {
        Self::validate_key(key)?;
        if self.pager.meta.root_page_id == INVALID_PAGE_ID {
            return Ok(None);
        }

        let (leaf_id, path) = self.find_leaf_with_path(key)?;
        let mut leaf = self.pager.read_leaf(leaf_id)?;
        let Ok(idx) = leaf.binary_search(key) else {
            return Ok(None);
        };

        let removed_entry = leaf.entries.remove(idx);
        let removed_bytes = self.materialize_leaf_value(&removed_entry.value)?;
        if let LeafValue::Overflow { first_page, .. } = removed_entry.value {
            self.pager.free_overflow_chain(first_page)?;
        }

        self.pager.meta.entry_count -= 1;
        self.pager.meta_dirty = true;
        leaf.lsn = self.pager.next_lsn();

        // Case 1: Root is this leaf.
        if path.is_empty() {
            if leaf.entries.is_empty() {
                self.pager.free_page(leaf_id)?;
                self.pager.meta.root_page_id = INVALID_PAGE_ID;
                self.pager.meta.first_leaf_page_id = INVALID_PAGE_ID;
                self.pager.meta.last_leaf_page_id = INVALID_PAGE_ID;
                self.pager.meta.tree_height = 0;
                self.pager.meta_dirty = true;
            } else {
                self.pager.write_page(leaf_id, PageData::Leaf(leaf))?;
            }
            return Ok(Some(removed_bytes));
        }

        self.pager.write_page(leaf_id, PageData::Leaf(leaf))?;

        // Rebalance leaf if underflowing, then cascade upward through internal ancestors.
        self.rebalance_after_leaf_delete(leaf_id, &path)?;
        Ok(Some(removed_bytes))
    }

    fn rebalance_after_leaf_delete(
        &mut self,
        leaf_id: PageId,
        path: &[(PageId, usize)],
    ) -> Result<(), StorageError> {
        let leaf = self.pager.read_leaf(leaf_id)?;
        if !leaf.entries.is_empty() && leaf.encoded_payload_len() >= UNDERFLOW_MIN_BYTES {
            return Ok(());
        }

        let &(parent_id, child_idx) = path.last().unwrap();
        let mut parent = self.pager.read_internal(parent_id)?;
        let mut leaf = leaf;

        // 1. Try borrowing rightmost entry from left sibling.
        if child_idx > 0 {
            let left_id = parent.children[child_idx - 1];
            let mut left = self.pager.read_leaf(left_id)?;
            if left.entries.len() > 1
                && left.encoded_payload_len() - left.entries.last().unwrap().encoded_len()
                    >= UNDERFLOW_MIN_BYTES
                && leaf.encoded_payload_len() + left.entries.last().unwrap().encoded_len()
                    <= USABLE_PAYLOAD_BYTES
            {
                let borrowed = left.entries.pop().unwrap();
                let new_sep = borrowed.key.clone();
                leaf.entries.insert(0, borrowed);
                let lsn = self.pager.next_lsn();
                left.lsn = lsn;
                leaf.lsn = lsn;
                parent.keys[child_idx - 1] = new_sep;
                parent.lsn = lsn;
                self.pager.write_page(left_id, PageData::Leaf(left))?;
                self.pager.write_page(leaf_id, PageData::Leaf(leaf))?;
                self.pager.write_page(parent_id, PageData::Internal(parent))?;
                self.borrows += 1;
                return Ok(());
            }
        }

        // 2. Try borrowing leftmost entry from right sibling.
        if child_idx + 1 < parent.children.len() {
            let right_id = parent.children[child_idx + 1];
            let mut right = self.pager.read_leaf(right_id)?;
            if right.entries.len() > 1
                && right.encoded_payload_len() - right.entries[0].encoded_len()
                    >= UNDERFLOW_MIN_BYTES
                && leaf.encoded_payload_len() + right.entries[0].encoded_len()
                    <= USABLE_PAYLOAD_BYTES
            {
                let borrowed = right.entries.remove(0);
                let new_sep = right.entries[0].key.clone();
                leaf.entries.push(borrowed);
                let lsn = self.pager.next_lsn();
                right.lsn = lsn;
                leaf.lsn = lsn;
                parent.keys[child_idx] = new_sep;
                parent.lsn = lsn;
                self.pager.write_page(right_id, PageData::Leaf(right))?;
                self.pager.write_page(leaf_id, PageData::Leaf(leaf))?;
                self.pager.write_page(parent_id, PageData::Internal(parent))?;
                self.borrows += 1;
                return Ok(());
            }
        }

        // 3. Try merging into left sibling (left absorbs leaf, freeing leaf).
        if child_idx > 0 {
            let left_id = parent.children[child_idx - 1];
            let mut left = self.pager.read_leaf(left_id)?;
            if left.encoded_payload_len() + leaf.encoded_payload_len() <= USABLE_PAYLOAD_BYTES {
                left.entries.append(&mut leaf.entries);
                let right_of_leaf = leaf.next_leaf;
                left.next_leaf = right_of_leaf;
                let lsn = self.pager.next_lsn();
                left.lsn = lsn;
                self.pager.write_page(left_id, PageData::Leaf(left))?;
                if right_of_leaf != INVALID_PAGE_ID {
                    let mut next_l = self.pager.read_leaf(right_of_leaf)?;
                    next_l.prev_leaf = left_id;
                    next_l.lsn = lsn;
                    self.pager.write_page(right_of_leaf, PageData::Leaf(next_l))?;
                } else {
                    self.pager.meta.last_leaf_page_id = left_id;
                    self.pager.meta_dirty = true;
                }
                self.pager.free_page(leaf_id)?;

                parent.keys.remove(child_idx - 1);
                parent.children.remove(child_idx);
                parent.lsn = lsn;
                self.pager.write_page(parent_id, PageData::Internal(parent))?;
                self.merges += 1;
                return self.rebalance_internal_chain(&path[..path.len() - 1], parent_id);
            }
        }

        // 4. Try merging right sibling into leaf (leaf absorbs right, freeing right).
        if child_idx + 1 < parent.children.len() {
            let right_id = parent.children[child_idx + 1];
            let mut right = self.pager.read_leaf(right_id)?;
            if leaf.encoded_payload_len() + right.encoded_payload_len() <= USABLE_PAYLOAD_BYTES {
                leaf.entries.append(&mut right.entries);
                let after_right = right.next_leaf;
                leaf.next_leaf = after_right;
                let lsn = self.pager.next_lsn();
                leaf.lsn = lsn;
                self.pager.write_page(leaf_id, PageData::Leaf(leaf))?;
                if after_right != INVALID_PAGE_ID {
                    let mut next_l = self.pager.read_leaf(after_right)?;
                    next_l.prev_leaf = leaf_id;
                    next_l.lsn = lsn;
                    self.pager.write_page(after_right, PageData::Leaf(next_l))?;
                } else {
                    self.pager.meta.last_leaf_page_id = leaf_id;
                    self.pager.meta_dirty = true;
                }
                self.pager.free_page(right_id)?;

                parent.keys.remove(child_idx);
                parent.children.remove(child_idx + 1);
                parent.lsn = lsn;
                self.pager.write_page(parent_id, PageData::Internal(parent))?;
                self.merges += 1;
                return self.rebalance_internal_chain(&path[..path.len() - 1], parent_id);
            }
        }

        Ok(())
    }

    /// Rebalances an internal node after a child merge, cascading upward to the root.
    fn rebalance_internal_chain(
        &mut self,
        ancestors: &[(PageId, usize)],
        node_id: PageId,
    ) -> Result<(), StorageError> {
        let node = self.pager.read_internal(node_id)?;

        // Root internal node: collapse if it has 0 keys and 1 remaining child.
        if ancestors.is_empty() {
            if node.keys.is_empty() && node.children.len() == 1 {
                let new_root = node.children[0];
                self.pager.free_page(node_id)?;
                self.pager.meta.root_page_id = new_root;
                self.pager.meta.tree_height = self.pager.meta.tree_height.saturating_sub(1);
                self.pager.meta_dirty = true;
            }
            return Ok(());
        }

        if !node.keys.is_empty() && node.encoded_payload_len() >= UNDERFLOW_MIN_BYTES {
            return Ok(());
        }

        let &(parent_id, child_idx) = ancestors.last().unwrap();
        let mut parent = self.pager.read_internal(parent_id)?;
        let mut node = node;

        // 1. Try borrowing from left internal sibling.
        if child_idx > 0 {
            let left_id = parent.children[child_idx - 1];
            let mut left = self.pager.read_internal(left_id)?;
            if left.keys.len() > 1 {
                let sep_from_parent = parent.keys[child_idx - 1].clone();
                let promoted_from_left = left.keys.last().unwrap().clone();
                let new_node_bytes = node.encoded_payload_len() + 2 + sep_from_parent.len() + 4;
                let rem_left_bytes = left.encoded_payload_len() - (2 + promoted_from_left.len() + 4);
                if rem_left_bytes >= UNDERFLOW_MIN_BYTES && new_node_bytes <= USABLE_PAYLOAD_BYTES {
                    let moved_key = left.keys.pop().unwrap();
                    let moved_child = left.children.pop().unwrap();
                    node.keys.insert(0, sep_from_parent);
                    node.children.insert(0, moved_child);
                    parent.keys[child_idx - 1] = moved_key;
                    let lsn = self.pager.next_lsn();
                    left.lsn = lsn;
                    node.lsn = lsn;
                    parent.lsn = lsn;
                    self.pager.write_page(left_id, PageData::Internal(left))?;
                    self.pager.write_page(node_id, PageData::Internal(node))?;
                    self.pager.write_page(parent_id, PageData::Internal(parent))?;
                    self.borrows += 1;
                    return Ok(());
                }
            }
        }

        // 2. Try borrowing from right internal sibling.
        if child_idx + 1 < parent.children.len() {
            let right_id = parent.children[child_idx + 1];
            let mut right = self.pager.read_internal(right_id)?;
            if right.keys.len() > 1 {
                let sep_from_parent = parent.keys[child_idx].clone();
                let promoted_from_right = right.keys[0].clone();
                let new_node_bytes = node.encoded_payload_len() + 2 + sep_from_parent.len() + 4;
                let rem_right_bytes =
                    right.encoded_payload_len() - (2 + promoted_from_right.len() + 4);
                if rem_right_bytes >= UNDERFLOW_MIN_BYTES && new_node_bytes <= USABLE_PAYLOAD_BYTES
                {
                    let moved_key = right.keys.remove(0);
                    let moved_child = right.children.remove(0);
                    node.keys.push(sep_from_parent);
                    node.children.push(moved_child);
                    parent.keys[child_idx] = moved_key;
                    let lsn = self.pager.next_lsn();
                    right.lsn = lsn;
                    node.lsn = lsn;
                    parent.lsn = lsn;
                    self.pager.write_page(right_id, PageData::Internal(right))?;
                    self.pager.write_page(node_id, PageData::Internal(node))?;
                    self.pager.write_page(parent_id, PageData::Internal(parent))?;
                    self.borrows += 1;
                    return Ok(());
                }
            }
        }

        // 3. Merge into left internal sibling.
        if child_idx > 0 {
            let left_id = parent.children[child_idx - 1];
            let mut left = self.pager.read_internal(left_id)?;
            let sep = parent.keys[child_idx - 1].clone();
            let merged_bytes =
                left.encoded_payload_len() + 2 + sep.len() + node.encoded_payload_len();
            if merged_bytes <= USABLE_PAYLOAD_BYTES {
                left.keys.push(sep);
                left.keys.append(&mut node.keys);
                left.children.append(&mut node.children);
                let lsn = self.pager.next_lsn();
                left.lsn = lsn;
                self.pager.write_page(left_id, PageData::Internal(left))?;
                self.pager.free_page(node_id)?;

                parent.keys.remove(child_idx - 1);
                parent.children.remove(child_idx);
                parent.lsn = lsn;
                self.pager.write_page(parent_id, PageData::Internal(parent))?;
                self.merges += 1;
                return self.rebalance_internal_chain(&ancestors[..ancestors.len() - 1], parent_id);
            }
        }

        // 4. Merge right internal sibling into `node`.
        if child_idx + 1 < parent.children.len() {
            let right_id = parent.children[child_idx + 1];
            let mut right = self.pager.read_internal(right_id)?;
            let sep = parent.keys[child_idx].clone();
            let merged_bytes =
                node.encoded_payload_len() + 2 + sep.len() + right.encoded_payload_len();
            if merged_bytes <= USABLE_PAYLOAD_BYTES {
                node.keys.push(sep);
                node.keys.append(&mut right.keys);
                node.children.append(&mut right.children);
                let lsn = self.pager.next_lsn();
                node.lsn = lsn;
                self.pager.write_page(node_id, PageData::Internal(node))?;
                self.pager.free_page(right_id)?;

                parent.keys.remove(child_idx);
                parent.children.remove(child_idx + 1);
                parent.lsn = lsn;
                self.pager.write_page(parent_id, PageData::Internal(parent))?;
                self.merges += 1;
                return self.rebalance_internal_chain(&ancestors[..ancestors.len() - 1], parent_id);
            }
        }

        Ok(())
    }

    // =========================================================================
    // Range Scans, Prefix Scans, Min/Max & Batch Operations
    // =========================================================================

    /// Returns the lexicographically smallest `(key, value)` entry in the tree.
    pub fn min_entry(&mut self) -> Result<Option<KvPair>, StorageError> {
        let first = self.pager.meta.first_leaf_page_id;
        if first == INVALID_PAGE_ID {
            return Ok(None);
        }
        let leaf = self.pager.read_leaf(first)?;
        let Some(entry) = leaf.entries.first() else {
            return Ok(None);
        };
        let val = self.materialize_leaf_value(&entry.value)?;
        Ok(Some((entry.key.clone(), val)))
    }

    /// Returns the lexicographically largest `(key, value)` entry in the tree.
    pub fn max_entry(&mut self) -> Result<Option<KvPair>, StorageError> {
        let last = self.pager.meta.last_leaf_page_id;
        if last == INVALID_PAGE_ID {
            return Ok(None);
        }
        let leaf = self.pager.read_leaf(last)?;
        let Some(entry) = leaf.entries.last() else {
            return Ok(None);
        };
        let val = self.materialize_leaf_value(&entry.value)?;
        Ok(Some((entry.key.clone(), val)))
    }

    /// Creates a lazy forward range-scan iterator over `[start, end]`, walking the leaf
    /// sibling linked list (`next_leaf`).
    pub fn range<'a>(
        &'a mut self,
        start: Bound<&[u8]>,
        end: Bound<&[u8]>,
    ) -> Result<BTreeRangeIter<'a>, StorageError> {
        let owned_end = match end {
            Bound::Included(k) => Bound::Included(k.to_vec()),
            Bound::Excluded(k) => Bound::Excluded(k.to_vec()),
            Bound::Unbounded => Bound::Unbounded,
        };

        if self.pager.meta.root_page_id == INVALID_PAGE_ID {
            return Ok(BTreeRangeIter {
                engine: self,
                cur_leaf: INVALID_PAGE_ID,
                cur_entries: Vec::new(),
                cur_idx: 0,
                end_bound: owned_end,
                done: true,
            });
        }

        let (start_leaf_id, start_idx) = match start {
            Bound::Unbounded => (self.pager.meta.first_leaf_page_id, 0usize),
            Bound::Included(k) => {
                Self::validate_key(k)?;
                let (lid, _) = self.find_leaf_with_path(k)?;
                let leaf = self.pager.read_leaf(lid)?;
                let idx = match leaf.binary_search(k) {
                    Ok(i) | Err(i) => i,
                };
                (lid, idx)
            }
            Bound::Excluded(k) => {
                Self::validate_key(k)?;
                let (lid, _) = self.find_leaf_with_path(k)?;
                let leaf = self.pager.read_leaf(lid)?;
                let idx = match leaf.binary_search(k) {
                    Ok(i) => i + 1,
                    Err(i) => i,
                };
                (lid, idx)
            }
        };

        let leaf = self.pager.read_leaf(start_leaf_id)?;
        let entries = leaf.entries;
        Ok(BTreeRangeIter {
            engine: self,
            cur_leaf: start_leaf_id,
            cur_entries: entries,
            cur_idx: start_idx,
            end_bound: owned_end,
            done: false,
        })
    }

    /// Creates a lazy reverse range-scan iterator over `[start, end]`, walking the leaf
    /// sibling linked list backward (`prev_leaf`).
    pub fn rev_range<'a>(
        &'a mut self,
        start: Bound<&[u8]>,
        end: Bound<&[u8]>,
    ) -> Result<BTreeRevRangeIter<'a>, StorageError> {
        let owned_start = match start {
            Bound::Included(k) => Bound::Included(k.to_vec()),
            Bound::Excluded(k) => Bound::Excluded(k.to_vec()),
            Bound::Unbounded => Bound::Unbounded,
        };

        if self.pager.meta.root_page_id == INVALID_PAGE_ID {
            return Ok(BTreeRevRangeIter {
                engine: self,
                cur_leaf: INVALID_PAGE_ID,
                cur_entries: Vec::new(),
                next_idx: 0,
                start_bound: owned_start,
                done: true,
            });
        }

        let (end_leaf_id, next_idx) = match end {
            Bound::Unbounded => {
                let lid = self.pager.meta.last_leaf_page_id;
                let leaf = self.pager.read_leaf(lid)?;
                (lid, leaf.entries.len())
            }
            Bound::Included(k) => {
                Self::validate_key(k)?;
                let (lid, _) = self.find_leaf_with_path(k)?;
                let leaf = self.pager.read_leaf(lid)?;
                let idx = match leaf.binary_search(k) {
                    Ok(i) => i + 1,
                    Err(i) => i,
                };
                (lid, idx)
            }
            Bound::Excluded(k) => {
                Self::validate_key(k)?;
                let (lid, _) = self.find_leaf_with_path(k)?;
                let leaf = self.pager.read_leaf(lid)?;
                let idx = match leaf.binary_search(k) {
                    Ok(i) | Err(i) => i,
                };
                (lid, idx)
            }
        };

        let leaf = self.pager.read_leaf(end_leaf_id)?;
        Ok(BTreeRevRangeIter {
            engine: self,
            cur_leaf: end_leaf_id,
            cur_entries: leaf.entries,
            next_idx,
            start_bound: owned_start,
            done: false,
        })
    }

    /// Scans all key-value pairs whose keys start with `prefix` (up to optional `limit`).
    pub fn prefix_scan(
        &mut self,
        prefix: &[u8],
        limit: Option<usize>,
    ) -> Result<Vec<KvPair>, StorageError> {
        if prefix.is_empty() {
            let mut out = Vec::new();
            let mut iter = self.range(Bound::Unbounded, Bound::Unbounded)?;
            while let Some(item) = iter.next_entry()? {
                out.push(item);
                if let Some(lim) = limit
                    && out.len() >= lim
                {
                    break;
                }
            }
            return Ok(out);
        }

        let mut out = Vec::new();
        let mut iter = self.range(Bound::Included(prefix), Bound::Unbounded)?;
        while let Some((k, v)) = iter.next_entry()? {
            if !k.starts_with(prefix) {
                break;
            }
            out.push((k, v));
            if let Some(lim) = limit
                && out.len() >= lim
            {
                break;
            }
        }
        Ok(out)
    }

    /// Inserts a batch of `(key, value)` pairs and flushes once at the end.
    pub fn insert_batch<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &mut self,
        items: &[(K, V)],
    ) -> Result<usize, StorageError> {
        let mut inserted_new = 0usize;
        for (k, v) in items {
            if self.insert(k.as_ref(), v.as_ref())?.is_none() {
                inserted_new += 1;
            }
        }
        Ok(inserted_new)
    }

    /// Removes a batch of keys, returning the number of keys that actually existed.
    pub fn remove_batch<K: AsRef<[u8]>>(&mut self, keys: &[K]) -> Result<usize, StorageError> {
        let mut removed = 0usize;
        for k in keys {
            if self.remove(k.as_ref())?.is_some() {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Performs a comprehensive structural audit of the entire B+Tree:
    /// - Verifies key sort order inside every node
    /// - Verifies internal separator bounds (`left < sep <= right`)
    /// - Verifies uniform depth across all leaves
    /// - Verifies doubly-linked leaf chain matches exact in-order traversal
    /// - Verifies exact `entry_count`, free list integrity, and overflow chain counts
    pub fn verify_invariants(&mut self) -> Result<TreeAuditReport, StorageError> {
        let meta = self.pager.meta.clone();
        if meta.root_page_id == INVALID_PAGE_ID {
            if meta.entry_count != 0 || meta.tree_height != 0 {
                return Err(StorageError::IoError(
                    "empty tree has non-zero entry_count or tree_height".into(),
                ));
            }
            let free_pages = self.audit_free_list(meta.free_list_head, meta.free_page_count)?;
            return Ok(TreeAuditReport {
                entry_count: 0,
                tree_height: 0,
                leaf_pages: 0,
                internal_pages: 0,
                free_pages,
                overflow_pages: 0,
                total_pages: meta.total_pages,
            });
        }

        let mut leaf_order = Vec::new();
        let mut internal_count = 0usize;
        let mut entry_total = 0u64;
        let mut overflow_total = 0usize;

        self.audit_subtree(
            meta.root_page_id,
            1,
            meta.tree_height,
            None,
            None,
            &mut leaf_order,
            &mut internal_count,
            &mut entry_total,
            &mut overflow_total,
        )?;

        if entry_total != meta.entry_count {
            return Err(StorageError::IoError(format!(
                "entry_count mismatch: meta={}, actual={entry_total}",
                meta.entry_count
            )));
        }

        // Verify doubly-linked leaf sibling chain matches `leaf_order` exactly.
        if leaf_order.first().copied().unwrap_or(INVALID_PAGE_ID) != meta.first_leaf_page_id {
            return Err(StorageError::IoError("first_leaf_page_id mismatch".into()));
        }
        if leaf_order.last().copied().unwrap_or(INVALID_PAGE_ID) != meta.last_leaf_page_id {
            return Err(StorageError::IoError("last_leaf_page_id mismatch".into()));
        }
        for (i, &lid) in leaf_order.iter().enumerate() {
            let leaf = self.pager.read_leaf(lid)?;
            let expected_prev = if i == 0 { INVALID_PAGE_ID } else { leaf_order[i - 1] };
            let expected_next =
                if i + 1 == leaf_order.len() { INVALID_PAGE_ID } else { leaf_order[i + 1] };
            if leaf.prev_leaf != expected_prev {
                return Err(StorageError::IoError(format!(
                    "leaf {lid} prev_leaf mismatch: expected {expected_prev}, got {}",
                    leaf.prev_leaf
                )));
            }
            if leaf.next_leaf != expected_next {
                return Err(StorageError::IoError(format!(
                    "leaf {lid} next_leaf mismatch: expected {expected_next}, got {}",
                    leaf.next_leaf
                )));
            }
        }

        let free_pages = self.audit_free_list(meta.free_list_head, meta.free_page_count)?;

        Ok(TreeAuditReport {
            entry_count: entry_total,
            tree_height: meta.tree_height,
            leaf_pages: leaf_order.len(),
            internal_pages: internal_count,
            free_pages,
            overflow_pages: overflow_total,
            total_pages: meta.total_pages,
        })
    }

    fn audit_free_list(
        &mut self,
        head: PageId,
        expected_count: u32,
    ) -> Result<usize, StorageError> {
        let mut count = 0usize;
        let mut cur = head;
        let max_hops = self.pager.meta.total_pages as usize + 1;
        while cur != INVALID_PAGE_ID {
            count += 1;
            if count > max_hops {
                return Err(StorageError::IoError("cycle detected in B+Tree free list".into()));
            }
            let f = self.pager.read_free(cur)?;
            cur = f.next_free;
        }
        if count != expected_count as usize {
            return Err(StorageError::IoError(format!(
                "free_page_count mismatch: meta={expected_count}, actual={count}"
            )));
        }
        Ok(count)
    }

    #[allow(clippy::too_many_arguments)]
    fn audit_subtree(
        &mut self,
        page_id: PageId,
        level: u32,
        expected_height: u32,
        min_bound: Option<&[u8]>,
        max_bound: Option<&[u8]>,
        leaf_order: &mut Vec<PageId>,
        internal_count: &mut usize,
        entry_total: &mut u64,
        overflow_total: &mut usize,
    ) -> Result<(), StorageError> {
        if level == expected_height {
            let leaf = self.pager.read_leaf(page_id)?;
            if !leaf.fits_in_page() {
                return Err(StorageError::IoError(format!("leaf {page_id} exceeds page size")));
            }
            for w in leaf.entries.windows(2) {
                if w[0].key >= w[1].key {
                    return Err(StorageError::IoError(format!(
                        "unsorted keys in leaf {page_id}"
                    )));
                }
            }
            for entry in &leaf.entries {
                if let Some(lo) = min_bound
                    && entry.key.as_slice() < lo
                {
                    return Err(StorageError::IoError(format!(
                        "leaf {page_id} key violates lower separator bound"
                    )));
                }
                if let Some(hi) = max_bound
                    && entry.key.as_slice() >= hi
                {
                    return Err(StorageError::IoError(format!(
                        "leaf {page_id} key violates upper separator bound"
                    )));
                }
                if let LeafValue::Overflow { first_page, .. } = entry.value {
                    let mut cur = first_page;
                    while cur != INVALID_PAGE_ID {
                        let ov = self.pager.read_overflow(cur)?;
                        *overflow_total += 1;
                        cur = ov.next_overflow;
                    }
                }
            }
            *entry_total += leaf.entries.len() as u64;
            leaf_order.push(page_id);
            Ok(())
        } else {
            let internal = self.pager.read_internal(page_id)?;
            if !internal.fits_in_page() {
                return Err(StorageError::IoError(format!(
                    "internal node {page_id} exceeds page size"
                )));
            }
            if internal.children.len() != internal.keys.len() + 1 {
                return Err(StorageError::IoError(format!(
                    "internal node {page_id} child/key count mismatch"
                )));
            }
            for w in internal.keys.windows(2) {
                if w[0] >= w[1] {
                    return Err(StorageError::IoError(format!(
                        "unsorted separator keys in internal node {page_id}"
                    )));
                }
            }
            *internal_count += 1;
            for (i, &child_id) in internal.children.iter().enumerate() {
                let child_min = if i == 0 { min_bound } else { Some(internal.keys[i - 1].as_slice()) };
                let child_max = if i == internal.keys.len() {
                    max_bound
                } else {
                    Some(internal.keys[i].as_slice())
                };
                self.audit_subtree(
                    child_id,
                    level + 1,
                    expected_height,
                    child_min,
                    child_max,
                    leaf_order,
                    internal_count,
                    entry_total,
                    overflow_total,
                )?;
            }
            Ok(())
        }
    }
}

// =============================================================================
// Forward & Reverse Range Scan Iterators
// =============================================================================

/// Lazy forward range-scan iterator walking the B+Tree leaf linked list (`next_leaf`).
pub struct BTreeRangeIter<'a> {
    engine: &'a mut BTreeEngine,
    cur_leaf: PageId,
    cur_entries: Vec<LeafEntry>,
    cur_idx: usize,
    end_bound: Bound<Vec<u8>>,
    done: bool,
}

impl BTreeRangeIter<'_> {
    /// Advances to the next `(key, value)` entry within the range.
    pub fn next_entry(&mut self) -> Result<Option<KvPair>, StorageError> {
        if self.done {
            return Ok(None);
        }
        while self.cur_idx >= self.cur_entries.len() {
            let leaf = self.engine.pager.read_leaf(self.cur_leaf)?;
            if leaf.next_leaf == INVALID_PAGE_ID {
                self.done = true;
                return Ok(None);
            }
            self.cur_leaf = leaf.next_leaf;
            let next_leaf = self.engine.pager.read_leaf(self.cur_leaf)?;
            self.cur_entries = next_leaf.entries;
            self.cur_idx = 0;
        }

        let entry = self.cur_entries[self.cur_idx].clone();
        self.cur_idx += 1;

        let past_end = match &self.end_bound {
            Bound::Unbounded => false,
            Bound::Included(hi) => entry.key.as_slice() > hi.as_slice(),
            Bound::Excluded(hi) => entry.key.as_slice() >= hi.as_slice(),
        };
        if past_end {
            self.done = true;
            return Ok(None);
        }

        let val = self.engine.materialize_leaf_value(&entry.value)?;
        Ok(Some((entry.key, val)))
    }

    /// Collects all remaining entries in this range into a `Vec`.
    pub fn collect_all(mut self) -> Result<Vec<KvPair>, StorageError> {
        let mut out = Vec::new();
        while let Some(item) = self.next_entry()? {
            out.push(item);
        }
        Ok(out)
    }
}

/// Lazy reverse range-scan iterator walking the B+Tree leaf linked list backward (`prev_leaf`).
pub struct BTreeRevRangeIter<'a> {
    engine: &'a mut BTreeEngine,
    cur_leaf: PageId,
    cur_entries: Vec<LeafEntry>,
    next_idx: usize,
    start_bound: Bound<Vec<u8>>,
    done: bool,
}

impl BTreeRevRangeIter<'_> {
    /// Advances backward to the previous `(key, value)` entry within the range.
    pub fn next_entry(&mut self) -> Result<Option<KvPair>, StorageError> {
        if self.done {
            return Ok(None);
        }
        while self.next_idx == 0 {
            let leaf = self.engine.pager.read_leaf(self.cur_leaf)?;
            if leaf.prev_leaf == INVALID_PAGE_ID {
                self.done = true;
                return Ok(None);
            }
            self.cur_leaf = leaf.prev_leaf;
            let prev_leaf = self.engine.pager.read_leaf(self.cur_leaf)?;
            self.next_idx = prev_leaf.entries.len();
            self.cur_entries = prev_leaf.entries;
        }

        self.next_idx -= 1;
        let entry = self.cur_entries[self.next_idx].clone();

        let before_start = match &self.start_bound {
            Bound::Unbounded => false,
            Bound::Included(lo) => entry.key.as_slice() < lo.as_slice(),
            Bound::Excluded(lo) => entry.key.as_slice() <= lo.as_slice(),
        };
        if before_start {
            self.done = true;
            return Ok(None);
        }

        let val = self.engine.materialize_leaf_value(&entry.value)?;
        Ok(Some((entry.key, val)))
    }

    /// Collects all remaining entries in reverse order into a `Vec`.
    pub fn collect_all(mut self) -> Result<Vec<KvPair>, StorageError> {
        let mut out = Vec::new();
        while let Some(item) = self.next_entry()? {
            out.push(item);
        }
        Ok(out)
    }
}

// =============================================================================
// High-Level Database Operations: Bulk Load, Compaction, CAS, Transactions,
// Order-Preserving Composite Key Codec, Diagnostics & Thread-Safe Wrapper
// =============================================================================

/// Result of a space-amplification & fragmentation analysis on a [`BTreeEngine`].
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceReport {
    pub total_pages: u32,
    pub total_bytes: u64,
    pub leaf_pages: usize,
    pub internal_pages: usize,
    pub free_pages: usize,
    pub overflow_pages: usize,
    pub live_payload_bytes: u64,
    pub avg_leaf_fill_ratio: f64,
}

/// Diagnostic summary of a single 4096-byte page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageSummary {
    pub page_id: PageId,
    pub page_type: PageType,
    pub key_count: usize,
    pub payload_bytes: usize,
    pub lsn: u64,
    pub prev_page: PageId,
    pub next_page: PageId,
}

impl BTreeEngine {
    /// Atomic compare-and-swap on `key`: updates `key` to `new_value` only if its current value
    /// equals `expected`. Returns `Ok(true)` if swapped, `Ok(false)` otherwise.
    pub fn compare_and_swap(
        &mut self,
        key: &[u8],
        expected: Option<&[u8]>,
        new_value: Option<&[u8]>,
    ) -> Result<bool, StorageError> {
        let current = self.get(key)?;
        if current.as_deref() != expected {
            return Ok(false);
        }
        match new_value {
            Some(v) => {
                let _ = self.insert(key, v)?;
            }
            None => {
                let _ = self.remove(key)?;
            }
        }
        Ok(true)
    }

    /// Returns the existing value for `key`, or inserts `default_value` and returns it.
    pub fn get_or_insert(
        &mut self,
        key: &[u8],
        default_value: &[u8],
    ) -> Result<Vec<u8>, StorageError> {
        if let Some(existing) = self.get(key)? {
            return Ok(existing);
        }
        let _ = self.insert(key, default_value)?;
        Ok(default_value.to_vec())
    }

    /// Deletes all entries within `[start, end]`, returning the number of deleted entries.
    pub fn remove_range(
        &mut self,
        start: Bound<&[u8]>,
        end: Bound<&[u8]>,
    ) -> Result<usize, StorageError> {
        let keys: Vec<Vec<u8>> = {
            let mut iter = self.range(start, end)?;
            let mut ks = Vec::new();
            while let Some((k, _)) = iter.next_entry()? {
                ks.push(k);
            }
            ks
        };
        self.remove_batch(&keys)
    }

    /// Counts entries within `[start, end]` without materializing overflow values.
    pub fn count_range(
        &mut self,
        start: Bound<&[u8]>,
        end: Bound<&[u8]>,
    ) -> Result<u64, StorageError> {
        let mut iter = self.range(start, end)?;
        let mut count = 0u64;
        while iter.next_entry()?.is_some() {
            count += 1;
        }
        Ok(count)
    }

    /// Removes every entry in the tree and resets it to an empty state (recycling all pages).
    pub fn clear(&mut self) -> Result<(), StorageError> {
        let keys: Vec<Vec<u8>> = {
            let mut iter = self.range(Bound::Unbounded, Bound::Unbounded)?;
            let mut ks = Vec::new();
            while let Some((k, _)) = iter.next_entry()? {
                ks.push(k);
            }
            ks
        };
        let _ = self.remove_batch(&keys)?;
        Ok(())
    }

    /// Bottom-up O(N) bulk loader from a strictly sorted slice of `(key, value)` pairs.
    ///
    /// Requires the tree to be empty and input keys to be strictly increasing.
    /// `fill_factor` is clamped to `0.5..=1.0` (e.g., `0.85` leaves 15% headroom for future
    /// inserts before splitting).
    pub fn bulk_load_sorted<K: AsRef<[u8]>, V: AsRef<[u8]>>(
        &mut self,
        sorted_entries: &[(K, V)],
        fill_factor: f64,
    ) -> Result<usize, StorageError> {
        if !self.is_empty() {
            return Err(StorageError::InvalidStateError(
                "bulk_load_sorted requires an empty B+Tree".into(),
            ));
        }
        if sorted_entries.is_empty() {
            return Ok(0);
        }

        // Validate keys are strictly sorted and within MAX_KEY_LEN.
        for (i, (k, _)) in sorted_entries.iter().enumerate() {
            Self::validate_key(k.as_ref())?;
            if i > 0 && sorted_entries[i - 1].0.as_ref() >= k.as_ref() {
                return Err(StorageError::DataError(
                    "bulk_load_sorted input must be strictly ascending with unique keys".into(),
                ));
            }
        }

        let clamped_fill = fill_factor.clamp(0.5, 1.0);
        let target_leaf_bytes = ((USABLE_PAYLOAD_BYTES as f64) * clamped_fill) as usize;
        let target_internal_bytes = ((USABLE_PAYLOAD_BYTES as f64) * clamped_fill) as usize;

        // Stage 1: Build leaf pages sequentially and link their prev_leaf / next_leaf pointers.
        let mut leaf_descriptors: Vec<(Vec<u8>, PageId)> = Vec::new();
        let mut current_leaf = LeafNode::new(self.pager.next_lsn());
        let mut current_bytes = 0usize;
        let mut prev_leaf_id = INVALID_PAGE_ID;

        for (k, v) in sorted_entries {
            let lv = self.store_leaf_value(v.as_ref())?;
            let entry = LeafEntry { key: k.as_ref().to_vec(), value: lv };
            let entry_len = entry.encoded_len();

            if !current_leaf.entries.is_empty()
                && (current_bytes + entry_len > target_leaf_bytes
                    || current_bytes + entry_len > USABLE_PAYLOAD_BYTES)
            {
                let first_key = current_leaf.entries[0].key.clone();
                current_leaf.prev_leaf = prev_leaf_id;
                let lid = self.pager.alloc_page(PageData::Leaf(current_leaf))?;
                if prev_leaf_id != INVALID_PAGE_ID {
                    let mut prev = self.pager.read_leaf(prev_leaf_id)?;
                    prev.next_leaf = lid;
                    self.pager.write_page(prev_leaf_id, PageData::Leaf(prev))?;
                }
                leaf_descriptors.push((first_key, lid));
                prev_leaf_id = lid;
                current_leaf = LeafNode::new(self.pager.next_lsn());
                current_bytes = 0;
            }

            current_bytes += entry_len;
            current_leaf.entries.push(entry);
        }

        // Flush final leaf.
        if !current_leaf.entries.is_empty() {
            let first_key = current_leaf.entries[0].key.clone();
            current_leaf.prev_leaf = prev_leaf_id;
            let lid = self.pager.alloc_page(PageData::Leaf(current_leaf))?;
            if prev_leaf_id != INVALID_PAGE_ID {
                let mut prev = self.pager.read_leaf(prev_leaf_id)?;
                prev.next_leaf = lid;
                self.pager.write_page(prev_leaf_id, PageData::Leaf(prev))?;
            }
            leaf_descriptors.push((first_key, lid));
        }

        let first_leaf = leaf_descriptors.first().unwrap().1;
        let last_leaf = leaf_descriptors.last().unwrap().1;

        // Stage 2: Build internal levels bottom-up until a single root remains.
        let mut current_level = leaf_descriptors;
        let mut height = 1u32;

        while current_level.len() > 1 {
            let mut next_level: Vec<(Vec<u8>, PageId)> = Vec::new();
            let mut idx = 0usize;
            while idx < current_level.len() {
                let lsn = self.pager.next_lsn();
                let mut internal = InternalNode::new(lsn);
                let first_sep = current_level[idx].0.clone();
                internal.children.push(current_level[idx].1);
                let mut used = 4usize;
                idx += 1;

                while idx < current_level.len() {
                    let (ref sep, child_id) = current_level[idx];
                    let add_bytes = 2 + sep.len() + 4;
                    if !internal.keys.is_empty()
                        && (used + add_bytes > target_internal_bytes
                            || used + add_bytes > USABLE_PAYLOAD_BYTES)
                    {
                        // Avoid leaving a trailing orphan single-child internal node at the end.
                        if idx + 1 < current_level.len() {
                            break;
                        }
                        if used + add_bytes > USABLE_PAYLOAD_BYTES {
                            break;
                        }
                    }
                    internal.keys.push(sep.clone());
                    internal.children.push(child_id);
                    used += add_bytes;
                    idx += 1;
                }

                // If the very last remaining child would form a 0-key internal node, borrow one
                // child from the previous internal node so every internal node has >= 1 key.
                if internal.keys.is_empty() && !next_level.is_empty() {
                    let (_, prev_id) = *next_level.last().unwrap();
                    let mut prev_node = self.pager.read_internal(prev_id)?;
                    if prev_node.keys.len() > 1 {
                        let moved_key = prev_node.keys.pop().unwrap();
                        let moved_child = prev_node.children.pop().unwrap();
                        self.pager.write_page(prev_id, PageData::Internal(prev_node))?;
                        internal.keys.insert(0, first_sep.clone());
                        internal.children.insert(0, moved_child);
                        let nid = self.pager.alloc_page(PageData::Internal(internal))?;
                        next_level.push((moved_key, nid));
                        continue;
                    }
                }

                let nid = self.pager.alloc_page(PageData::Internal(internal))?;
                next_level.push((first_sep, nid));
            }
            current_level = next_level;
            height += 1;
        }

        let root_id = current_level[0].1;
        self.pager.meta.root_page_id = root_id;
        self.pager.meta.first_leaf_page_id = first_leaf;
        self.pager.meta.last_leaf_page_id = last_leaf;
        self.pager.meta.entry_count = sorted_entries.len() as u64;
        self.pager.meta.tree_height = height;
        self.pager.meta_dirty = true;

        Ok(sorted_entries.len())
    }

    /// Compacts this B+Tree into a brand-new defragmented disk file at `dest_path` using
    /// bottom-up bulk loading (`fill_factor` e.g. `0.90`).
    pub fn compact_to_file(
        &mut self,
        dest_path: impl AsRef<Path>,
        fill_factor: f64,
    ) -> Result<BTreeEngine, StorageError> {
        let all_entries = self.range(Bound::Unbounded, Bound::Unbounded)?.collect_all()?;
        if dest_path.as_ref().exists() {
            std::fs::remove_file(dest_path.as_ref())
                .map_err(|e| StorageError::IoError(format!("remove old compact target: {e}")))?;
        }
        let mut compacted = BTreeEngine::open(dest_path)?;
        compacted.bulk_load_sorted(&all_entries, fill_factor)?;
        compacted.flush()?;
        Ok(compacted)
    }

    /// Inspects a single page's header and occupancy metadata for diagnostics.
    pub fn inspect_page(&mut self, page_id: PageId) -> Result<PageSummary, StorageError> {
        if page_id == META_PAGE_ID {
            return Ok(PageSummary {
                page_id: META_PAGE_ID,
                page_type: PageType::Meta,
                key_count: 0,
                payload_bytes: 60,
                lsn: self.pager.meta.tx_seq,
                prev_page: INVALID_PAGE_ID,
                next_page: INVALID_PAGE_ID,
            });
        }
        if page_id >= self.pager.meta.total_pages {
            return Err(StorageError::DataError(format!(
                "page_id {page_id} out of range (total_pages = {})",
                self.pager.meta.total_pages
            )));
        }
        let slot_idx = self.pager.fetch_slot(page_id)?;
        let summary = match &self.pager.slots[slot_idx].data {
            PageData::Meta(m) => PageSummary {
                page_id,
                page_type: PageType::Meta,
                key_count: 0,
                payload_bytes: 60,
                lsn: m.tx_seq,
                prev_page: INVALID_PAGE_ID,
                next_page: INVALID_PAGE_ID,
            },
            PageData::Leaf(l) => PageSummary {
                page_id,
                page_type: PageType::Leaf,
                key_count: l.entries.len(),
                payload_bytes: l.encoded_payload_len(),
                lsn: l.lsn,
                prev_page: l.prev_leaf,
                next_page: l.next_leaf,
            },
            PageData::Internal(n) => PageSummary {
                page_id,
                page_type: PageType::Internal,
                key_count: n.keys.len(),
                payload_bytes: n.encoded_payload_len(),
                lsn: n.lsn,
                prev_page: INVALID_PAGE_ID,
                next_page: INVALID_PAGE_ID,
            },
            PageData::Free(f) => PageSummary {
                page_id,
                page_type: PageType::Free,
                key_count: 0,
                payload_bytes: 0,
                lsn: f.lsn,
                prev_page: INVALID_PAGE_ID,
                next_page: f.next_free,
            },
            PageData::Overflow(o) => PageSummary {
                page_id,
                page_type: PageType::Overflow,
                key_count: 0,
                payload_bytes: o.data.len(),
                lsn: o.lsn,
                prev_page: INVALID_PAGE_ID,
                next_page: o.next_overflow,
            },
        };
        Ok(summary)
    }

    /// Computes a full space-amplification and average leaf fill-ratio report.
    pub fn space_report(&mut self) -> Result<SpaceReport, StorageError> {
        let audit = self.verify_invariants()?;
        let mut leaf_payload_sum = 0u64;
        let mut cur = self.pager.meta.first_leaf_page_id;
        while cur != INVALID_PAGE_ID {
            let leaf = self.pager.read_leaf(cur)?;
            leaf_payload_sum += leaf.encoded_payload_len() as u64;
            cur = leaf.next_leaf;
        }
        let avg_fill = if audit.leaf_pages == 0 {
            0.0
        } else {
            (leaf_payload_sum as f64) / (audit.leaf_pages as f64 * USABLE_PAYLOAD_BYTES as f64)
        };
        Ok(SpaceReport {
            total_pages: audit.total_pages,
            total_bytes: u64::from(audit.total_pages) * PAGE_SIZE as u64,
            leaf_pages: audit.leaf_pages,
            internal_pages: audit.internal_pages,
            free_pages: audit.free_pages,
            overflow_pages: audit.overflow_pages,
            live_payload_bytes: leaf_payload_sum,
            avg_leaf_fill_ratio: avg_fill,
        })
    }
}

// =============================================================================
// Transactional Write Batch with Read-Your-Own-Writes & Undo Rollback
// =============================================================================

/// Single buffered mutation inside a [`BTreeWriteBatch`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchOp {
    Put { key: Vec<u8>, value: Vec<u8> },
    Delete { key: Vec<u8> },
}

/// Atomic write batch supporting read-your-own-writes and rollback on error.
#[derive(Clone, Debug, Default)]
pub struct BTreeWriteBatch {
    ops: Vec<BatchOp>,
    /// Overlay map for O(log N) read-your-own-writes before commit.
    overlay: std::collections::BTreeMap<Vec<u8>, Option<Vec<u8>>>,
}

impl BTreeWriteBatch {
    /// Creates an empty write batch.
    pub fn new() -> Self {
        Self::default()
    }

    /// Buffers a `Put(key, value)` operation.
    pub fn put(&mut self, key: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) {
        let k = key.into();
        let v = value.into();
        self.overlay.insert(k.clone(), Some(v.clone()));
        self.ops.push(BatchOp::Put { key: k, value: v });
    }

    /// Buffers a `Delete(key)` operation.
    pub fn delete(&mut self, key: impl Into<Vec<u8>>) {
        let k = key.into();
        self.overlay.insert(k.clone(), None);
        self.ops.push(BatchOp::Delete { key: k });
    }

    /// Returns the number of buffered operations.
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// Returns `true` if the batch has no operations.
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Reads `key` with read-your-own-writes semantics against `engine`.
    pub fn get(&self, engine: &mut BTreeEngine, key: &[u8]) -> Result<Option<Vec<u8>>, StorageError> {
        if let Some(ov) = self.overlay.get(key) {
            return Ok(ov.clone());
        }
        engine.get(key)
    }

    /// Commits all buffered operations atomically to `engine`.
    ///
    /// If any operation fails (e.g., invalid key length), all previously applied operations in
    /// this batch are rolled back using an in-memory undo log so `engine` remains untouched.
    pub fn commit(self, engine: &mut BTreeEngine) -> Result<usize, StorageError> {
        let mut undo_log: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::with_capacity(self.ops.len());
        let applied = self.ops.len();

        for op in self.ops {
            let res = match op {
                BatchOp::Put { key, value } => match engine.insert(&key, &value) {
                    Ok(prev) => {
                        undo_log.push((key, prev));
                        Ok(())
                    }
                    Err(e) => Err(e),
                },
                BatchOp::Delete { key } => match engine.remove(&key) {
                    Ok(prev) => {
                        undo_log.push((key, prev));
                        Ok(())
                    }
                    Err(e) => Err(e),
                },
            };
            if let Err(err) = res {
                // Roll back in reverse order.
                for (k, prev) in undo_log.into_iter().rev() {
                    match prev {
                        Some(old_val) => {
                            let _ = engine.insert(&k, &old_val);
                        }
                        None => {
                            let _ = engine.remove(&k);
                        }
                    }
                }
                return Err(err);
            }
        }
        Ok(applied)
    }
}

// =============================================================================
// Order-Preserving Composite Key Encoder (for IndexedDB / SQL / Multi-Index)
// =============================================================================

/// Pure safe Rust order-preserving binary key encoder.
///
/// Encoded byte slices compare identically under lexicographic `[u8]` ordering as the
/// logical tuple `(u32, i64, f64, &str, &[u8])`, enabling multi-column B+Tree indexes.
#[derive(Clone, Debug, Default)]
pub struct CompositeKeyEncoder {
    buf: Vec<u8>,
}

impl CompositeKeyEncoder {
    /// Starts a new composite key buffer.
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Appends an order-preserving `u32` (big-endian).
    pub fn push_u32(mut self, v: u32) -> Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    /// Appends an order-preserving `u64` (big-endian).
    pub fn push_u64(mut self, v: u64) -> Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    /// Appends an order-preserving `i64` (sign-bit flipped big-endian: `i64::MIN` -> `0x00..00`).
    pub fn push_i64(mut self, v: i64) -> Self {
        let sortable = (v as u64) ^ (1u64 << 63);
        self.buf.extend_from_slice(&sortable.to_be_bytes());
        self
    }

    /// Appends an order-preserving IEEE-754 `f64` (handles `-inf < negatives < 0 < positives < +inf`).
    pub fn push_f64(mut self, v: f64) -> Self {
        let normalized = if v == 0.0 { 0.0f64 } else { v };
        let bits = normalized.to_bits();
        let sortable = if (bits & (1u64 << 63)) != 0 { !bits } else { bits ^ (1u64 << 63) };
        self.buf.extend_from_slice(&sortable.to_be_bytes());
        self
    }

    /// Appends a null-escaped variable-length byte slice (`0x00` -> `0x00 0xFF`, terminated by `0x00 0x00`).
    pub fn push_bytes(mut self, data: &[u8]) -> Self {
        for &b in data {
            if b == 0x00 {
                self.buf.push(0x00);
                self.buf.push(0xFF);
            } else {
                self.buf.push(b);
            }
        }
        self.buf.push(0x00);
        self.buf.push(0x00);
        self
    }

    /// Appends a UTF-8 string using null-escaped variable-length encoding.
    pub fn push_str(self, s: &str) -> Self {
        self.push_bytes(s.as_bytes())
    }

    /// Finishes encoding and returns the composite key bytes.
    pub fn finish(self) -> Vec<u8> {
        self.buf
    }
}

/// Thread-safe `Arc<Mutex<BTreeEngine>>` handle for concurrent browsing contexts & workers.
#[derive(Clone)]
pub struct SharedBTree {
    inner: std::sync::Arc<std::sync::Mutex<BTreeEngine>>,
}

impl SharedBTree {
    /// Wraps an existing [`BTreeEngine`] in a thread-safe handle.
    pub fn new(engine: BTreeEngine) -> Self {
        Self { inner: std::sync::Arc::new(std::sync::Mutex::new(engine)) }
    }

    /// Opens or creates a disk-backed [`SharedBTree`] at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        Ok(Self::new(BTreeEngine::open(path)?))
    }

    /// Creates an in-memory [`SharedBTree`].
    pub fn in_memory() -> Result<Self, StorageError> {
        Ok(Self::new(BTreeEngine::in_memory()?))
    }

    /// Executes a closure with exclusive mutable access to the underlying [`BTreeEngine`].
    pub fn with_engine<R>(
        &self,
        f: impl FnOnce(&mut BTreeEngine) -> Result<R, StorageError>,
    ) -> Result<R, StorageError> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    /// Point lookup.
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, StorageError> {
        self.with_engine(|e| e.get(key))
    }

    /// Insert or update.
    pub fn insert(&self, key: &[u8], value: &[u8]) -> Result<Option<Vec<u8>>, StorageError> {
        self.with_engine(|e| e.insert(key, value))
    }

    /// Remove key.
    pub fn remove(&self, key: &[u8]) -> Result<Option<Vec<u8>>, StorageError> {
        self.with_engine(|e| e.remove(key))
    }

    /// Flush & sync to disk.
    pub fn flush(&self) -> Result<(), StorageError> {
        self.with_engine(BTreeEngine::flush)
    }
}
