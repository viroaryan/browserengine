//! `nirvana_storage` — Sovereign Browser Storage Stack (`#![forbid(unsafe_code)]`).
//!
//! Unifies:
//! - **IndexedDB v2/v3** (`idb`): origin-partitioned databases, schema versioning, key paths,
//!   autoIncrement key generators, unique & multiEntry indexes, atomic transactional rollback,
//!   4-direction cursors, and CRC-32 verified `NSDB` binary disk persistence.
//! - **CacheStorage & Cache** (`cache`): W3C Fetch/ServiceWorker response cache with RFC 9110
//!   `Vary` header matching, `ignoreSearch`/`ignoreMethod`/`ignoreVary`, and `NSDB` persistence.
//! - **OPFS** (`opfs`): Origin Private File System (`navigator.storage.getDirectory()`).
//! - **StorageManager & Quota** (`quota`): `estimate()`, `persist()`, `persisted()`, and LRU eviction.
#![forbid(unsafe_code)]

pub mod btree;
pub mod cache;
pub mod idb;
pub mod key;
pub mod opfs;
pub mod quota;
pub mod vault_fts_history;
pub mod wal;

use std::path::Path;

pub use btree::{
    BTREE_FORMAT_VERSION, BTREE_MAGIC, BTreeConfig, BTreeEngine, BTreeRangeIter,
    BTreeRevRangeIter, BTreeStats, BTreeWriteBatch, BatchOp, CompositeKeyEncoder,
    DEFAULT_CACHE_CAPACITY, INVALID_PAGE_ID, KvPair, MAX_INLINE_VALUE_LEN, MAX_KEY_LEN,
    META_PAGE_ID, PAGE_SIZE, PageId, PageSummary, PageType, SharedBTree, SpaceReport,
    TreeAuditReport,
};
pub use cache::{CacheQueryOptions, CacheStorageEngine, CachedRequest, CachedResponse};
pub use idb::{
    CursorDirection, CursorEntry, DatabaseInfo, IdbCursor, IdbEngine, IndexOptions,
    ObjectStoreOptions, OpenResult, TransactionMode, TxId,
};
pub use key::{IdbKey, IdbKeyRange, KeyPath, StorageError};
pub use opfs::{OpfsEngine, OpfsEntryInfo, OpfsKind};
pub use quota::{
    DEFAULT_GLOBAL_QUOTA_BYTES, DEFAULT_ORIGIN_QUOTA_BYTES, QuotaManager, StorageEstimate,
    UsageDetails,
};
pub use vault_fts_history::{
    Blake2b, Bm25Config, Bm25Ranker, BookmarkCrdtSync, BookmarkId, BookmarkNode, BookmarkNodeKind,
    BookmarkTree, ChaCha20, ChaCha20Poly1305, CryptoError, Csprng, DocId, EncryptedSyncDelta,
    EncryptedVault, EncryptedVaultEntry, FieldMask, FrecencyConfig, FrecencyScorer, FtsExpr,
    FtsHistoryIndex, FtsQuery, FtsQueryError, FtsToken, FtsTokenizer, FullSyncDelta, HChaCha20,
    HistoryEntry, HkdfSha256, HlcTimestamp, HmacSha1, HmacSha256, HmacSha512, HybridLogicalClock,
    IndexStats, InvertedIndex, LwwBias, LwwElementSet, LwwRegister, MemoryHardKdf,
    MemoryHardKdfParams, OmniboxSuggestion, OriginMatchQuality, OriginMatcher, ParsedOrigin,
    PasskeyEntry, PasswordEntry, PasswordGenerator, PasswordGeneratorConfig, PasswordStrengthLevel,
    PasswordStrengthReport, PaymentCardBrand, PaymentCardEntry, Pbkdf2Sha256, Poly1305,
    Posting, PrefixTrie, SearchHit, SecureBytes, SecureNoteEntry, Sha1, Sha256, Sha512,
    SuggestionSource, SyncBookmarkRecord, SyncDelta, SyncHistoryRecord, SyncReplicaId, SyncSummary,
    TermId, TokenizerConfig, TotpAlgorithm, TotpConfig, TotpGenerator, VaultAuditReport, VaultBlob,
    VaultCredential, VaultEntryId, VaultEntryKind, VaultError, VaultKdfMode, VaultPolicy,
    VaultState, VisitRecord, VisitType, XChaCha20Poly1305, analyze_password_strength,
    base32_decode, base32_encode, constant_time_eq, constant_time_select, luhn_validate,
    normalize_url_for_index, zeroize_bytes,
};

/// Unified thread-safe storage hub shared across browsing contexts, Workers, and Service Workers.
#[derive(Clone, Default)]
pub struct StorageHub {
    pub idb: IdbEngine,
    pub caches: CacheStorageEngine,
    pub opfs: OpfsEngine,
    pub quota: QuotaManager,
}

impl std::fmt::Debug for StorageHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StorageHub").finish_non_exhaustive()
    }
}

impl StorageHub {
    /// Creates an ephemeral in-memory storage hub (for private tabs and tests).
    pub fn in_memory() -> Self {
        Self {
            idb: IdbEngine::in_memory(),
            caches: CacheStorageEngine::in_memory(),
            opfs: OpfsEngine::in_memory(),
            quota: QuotaManager::default(),
        }
    }

    /// Creates a disk-backed storage hub persisting under `root_dir`.
    pub fn persistent(root_dir: impl AsRef<Path>) -> Self {
        let p = root_dir.as_ref();
        Self {
            idb: IdbEngine::persistent(p),
            caches: CacheStorageEngine::persistent(p),
            opfs: OpfsEngine::persistent(p),
            quota: QuotaManager::default(),
        }
    }

    /// Computes W3C `navigator.storage.estimate()` for `origin`, including optional Web Storage bytes.
    pub fn estimate(&self, origin: &str, local_storage_bytes: u64) -> StorageEstimate {
        self.quota.touch(origin);
        let details = UsageDetails {
            indexed_db: self.idb.origin_usage_bytes(origin),
            caches: self.caches.origin_usage_bytes(origin),
            opfs: self.opfs.origin_usage_bytes(origin),
            local_storage: local_storage_bytes,
        };
        StorageEstimate {
            usage: details.total(),
            quota: self.quota.origin_quota(),
            usage_details: details,
        }
    }

    /// Clears all IndexedDB, CacheStorage, and OPFS data for `origin` (Clear Site Data / LRU eviction).
    pub fn clear_origin(&self, origin: &str) {
        self.idb.clear_origin(origin);
        self.caches.clear_origin(origin);
        self.opfs.clear_origin(origin);
    }
}
