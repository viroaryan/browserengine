//! W3C Storage Standard `StorageManager` & Quota Manager.
//!
//! Tracks per-origin usage across IndexedDB, CacheStorage, OPFS, and Web Storage,
//! supports `navigator.storage.estimate()`, `persist()`, `persisted()`, and LRU eviction
//! of best-effort origins when global pool pressure rises.
#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::key::StorageError;

/// Default per-origin storage quota (256 MiB).
pub const DEFAULT_ORIGIN_QUOTA_BYTES: u64 = 256 * 1024 * 1024;
/// Default global browser storage pool across all origins (2 GiB).
pub const DEFAULT_GLOBAL_QUOTA_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Per-subsystem usage breakdown (`navigator.storage.estimate().usageDetails`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageDetails {
    pub indexed_db: u64,
    pub caches: u64,
    pub opfs: u64,
    pub local_storage: u64,
}

impl UsageDetails {
    pub fn total(&self) -> u64 {
        self.indexed_db
            .saturating_add(self.caches)
            .saturating_add(self.opfs)
            .saturating_add(self.local_storage)
    }
}

/// W3C `StorageEstimate` returned by `navigator.storage.estimate()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageEstimate {
    pub usage: u64,
    pub quota: u64,
    pub usage_details: UsageDetails,
}

struct QuotaInner {
    origin_quota: u64,
    global_quota: u64,
    persisted_origins: HashSet<String>,
    last_access_ms: HashMap<String, u64>,
}

/// Thread-safe origin quota policy & LRU tracker.
#[derive(Clone)]
pub struct QuotaManager {
    inner: Arc<Mutex<QuotaInner>>,
}

impl Default for QuotaManager {
    fn default() -> Self {
        Self::new(DEFAULT_ORIGIN_QUOTA_BYTES, DEFAULT_GLOBAL_QUOTA_BYTES)
    }
}

impl QuotaManager {
    pub fn new(origin_quota: u64, global_quota: u64) -> Self {
        Self {
            inner: Arc::new(Mutex::new(QuotaInner {
                origin_quota: origin_quota.max(64 * 1024),
                global_quota: global_quota.max(origin_quota.max(64 * 1024)),
                persisted_origins: HashSet::new(),
                last_access_ms: HashMap::new(),
            })),
        }
    }

    pub fn origin_quota(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).origin_quota
    }

    pub fn global_quota(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).global_quota
    }

    /// Marks `origin` as recently touched for LRU eviction ordering.
    pub fn touch(&self, origin: &str) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.last_access_ms.insert(origin.to_string(), now);
    }

    /// Requests persistent storage for `origin` (`navigator.storage.persist()`).
    /// Rejects opaque (`"null"`) and non-secure origins per W3C Storage §5.
    pub fn request_persist(&self, origin: &str) -> bool {
        if origin.is_empty() || origin == "null" {
            return false;
        }
        let secure = origin.starts_with("https://")
            || origin.starts_with("http://localhost")
            || origin.starts_with("http://127.0.0.1");
        if !secure {
            return false;
        }
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.persisted_origins.insert(origin.to_string());
        true
    }

    /// Returns whether `origin` currently holds the `"persistent"` bucket mode.
    pub fn is_persisted(&self, origin: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .persisted_origins
            .contains(origin)
    }

    /// Checks whether adding `additional_bytes` for `origin` fits within its per-origin quota.
    pub fn check_origin_budget(
        &self,
        origin: &str,
        current_usage: u64,
        additional_bytes: u64,
    ) -> Result<(), StorageError> {
        let quota = self.origin_quota();
        if current_usage.saturating_add(additional_bytes) > quota {
            return Err(StorageError::QuotaExceededError(format!(
                "origin '{origin}' exceeded storage quota ({quota} bytes)"
            )));
        }
        Ok(())
    }

    /// Returns best-effort (non-persisted) origins ordered least-recently-used first,
    /// so the caller (`StorageHub`) can evict them under global disk pressure.
    pub fn eviction_candidates(&self) -> Vec<String> {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<(String, u64)> = st
            .last_access_ms
            .iter()
            .filter(|(orig, _)| !st.persisted_origins.contains(orig.as_str()))
            .map(|(orig, &ts)| (orig.clone(), ts))
            .collect();
        list.sort_by_key(|(_, ts)| *ts);
        list.into_iter().map(|(o, _)| o).collect()
    }
}
