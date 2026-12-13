//! Worker resource accounting, origin quotas, and telemetry (`WorkerPoolStats`).
//!
//! Tracks live dedicated & shared worker counts, messages posted/delivered, bytes cloned,
//! and enforces per-origin concurrency budgets so runaway tabs cannot exhaust OS threads.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Default per-origin cap on simultaneously active workers (dedicated + shared).
pub const DEFAULT_ORIGIN_WORKER_CAP: usize = 16;

/// Snapshot of worker subsystem telemetry for DevTools & diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerPoolStats {
    pub spawned_total: u64,
    pub terminated_total: u64,
    pub active_dedicated: usize,
    pub active_shared: usize,
    pub messages_posted: u64,
    pub messages_delivered: u64,
    pub bytes_cloned: u64,
    pub errors_total: u64,
}

/// Thread-safe per-origin worker quota tracker & telemetry collector.
#[derive(Clone)]
pub struct WorkerTelemetry {
    origin_cap: usize,
    per_origin: Arc<Mutex<HashMap<String, usize>>>,
    spawned: Arc<AtomicU64>,
    terminated: Arc<AtomicU64>,
    posted: Arc<AtomicU64>,
    delivered: Arc<AtomicU64>,
    bytes_cloned: Arc<AtomicU64>,
    errors: Arc<AtomicU64>,
}

impl Default for WorkerTelemetry {
    fn default() -> Self {
        Self::new(DEFAULT_ORIGIN_WORKER_CAP)
    }
}

impl WorkerTelemetry {
    pub fn new(origin_cap: usize) -> Self {
        Self {
            origin_cap: origin_cap.max(1),
            per_origin: Arc::new(Mutex::new(HashMap::new())),
            spawned: Arc::new(AtomicU64::new(0)),
            terminated: Arc::new(AtomicU64::new(0)),
            posted: Arc::new(AtomicU64::new(0)),
            delivered: Arc::new(AtomicU64::new(0)),
            bytes_cloned: Arc::new(AtomicU64::new(0)),
            errors: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Reserves one worker slot for `origin`, failing if the origin cap would be exceeded.
    pub fn try_acquire(&self, origin: &str) -> Result<(), String> {
        let mut map = self.per_origin.lock().unwrap_or_else(|e| e.into_inner());
        let count = map.entry(origin.to_string()).or_insert(0);
        if *count >= self.origin_cap {
            return Err(format!(
                "origin '{origin}' reached worker concurrency limit ({})",
                self.origin_cap
            ));
        }
        *count += 1;
        self.spawned.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Releases a previously reserved worker slot for `origin`.
    pub fn release(&self, origin: &str) {
        let mut map = self.per_origin.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = map.get_mut(origin) {
            *c = c.saturating_sub(1);
            if *c == 0 {
                map.remove(origin);
            }
        }
        self.terminated.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_post(&self, approx_bytes: usize) {
        self.posted.fetch_add(1, Ordering::Relaxed);
        self.bytes_cloned.fetch_add(approx_bytes as u64, Ordering::Relaxed);
    }

    pub fn record_deliver(&self) {
        self.delivered.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_error(&self) {
        self.errors.fetch_add(1, Ordering::Relaxed);
    }

    pub fn active_for_origin(&self, origin: &str) -> usize {
        self.per_origin
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(origin)
            .copied()
            .unwrap_or(0)
    }

    pub fn snapshot(&self, active_dedicated: usize, active_shared: usize) -> WorkerPoolStats {
        WorkerPoolStats {
            spawned_total: self.spawned.load(Ordering::Relaxed),
            terminated_total: self.terminated.load(Ordering::Relaxed),
            active_dedicated,
            active_shared,
            messages_posted: self.posted.load(Ordering::Relaxed),
            messages_delivered: self.delivered.load(Ordering::Relaxed),
            bytes_cloned: self.bytes_cloned.load(Ordering::Relaxed),
            errors_total: self.errors.load(Ordering::Relaxed),
        }
    }
}
