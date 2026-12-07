//! Web Storage API (localStorage and sessionStorage) per the WHATWG Storage standard.
//!
//! The backend is origin-partitioned, quota-limited, and evicts oldest entries before it
//! ever refuses a write:
//!
//! * every entry is stored under its origin key, so a document from another origin on the
//!   same tab can never read the previous origin's keys;
//! * a total byte quota (~5 MB) applies across all origins and both storage types;
//! * a per-value byte cap (64 KB) rejects oversized single writes;
//! * when the total quota would be crossed, the oldest entries of the writing origin are
//!   evicted first, then the oldest entries globally, so writes keep succeeding and a page
//!   degrades to a small rolling window instead of throwing immediately.
//!
//! Rejections are counted in [`SandboxCounters::quota_rejections`] and surfaced by the
//! engine as telemetry.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use priti12::{Value, Vm};

use crate::host::{arg, arg_str, js_str};
use nirvana_net::sandbox::SandboxCounters;

/// Default total Web Storage quota across all origins and both storage types (5 MiB).
pub const DEFAULT_TOTAL_QUOTA_BYTES: usize = 5 * 1024 * 1024;

/// Default maximum size of a single stored value (64 KiB).
pub const DEFAULT_MAX_VALUE_BYTES: usize = 64 * 1024;

/// Why a storage write was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaError {
    /// The value alone exceeds the per-value cap.
    ValueTooLarge,
    /// The total quota is exhausted and eviction could not free enough space.
    TotalQuotaExceeded,
}

impl QuotaError {
    /// Returns a short stable label used in telemetry and error strings.
    pub fn label(self) -> &'static str {
        match self {
            QuotaError::ValueTooLarge => "value_too_large",
            QuotaError::TotalQuotaExceeded => "total_quota_exceeded",
        }
    }
}

/// Origin-partitioned Web Storage backend shared by every document realm of a tab.
#[derive(Debug, Clone)]
pub struct StorageBackend {
    pub local_entries: HashMap<String, Vec<(String, String)>>,
    pub session_entries: HashMap<String, Vec<(String, String)>>,
    quota_bytes: usize,
    max_value_bytes: usize,
    counters: SandboxCounters,
}

impl Default for StorageBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl StorageBackend {
    /// Creates a new empty storage backend with the default quotas.
    pub fn new() -> Self {
        Self {
            local_entries: HashMap::new(),
            session_entries: HashMap::new(),
            quota_bytes: DEFAULT_TOTAL_QUOTA_BYTES,
            max_value_bytes: DEFAULT_MAX_VALUE_BYTES,
            counters: SandboxCounters::default(),
        }
    }

    /// Creates a backend with explicit total and per-value byte quotas.
    pub fn with_quota(total_quota_bytes: usize, max_value_bytes: usize) -> Self {
        Self {
            quota_bytes: total_quota_bytes,
            max_value_bytes,
            ..Self::new()
        }
    }

    /// Attaches shared enforcement counters.
    pub fn set_counters(&mut self, counters: SandboxCounters) {
        self.counters = counters;
    }

    /// Returns the total byte quota.
    pub fn quota_bytes(&self) -> usize {
        self.quota_bytes
    }

    /// Returns the per-value byte cap.
    pub fn max_value_bytes(&self) -> usize {
        self.max_value_bytes
    }

    /// Returns the bytes currently retained by all origins and both storage types.
    pub fn usage_bytes(&self) -> usize {
        Self::map_usage(&self.local_entries) + Self::map_usage(&self.session_entries)
    }

    /// Returns the bytes retained for one origin and storage type.
    pub fn origin_usage(&self, origin: &str, is_session: bool) -> usize {
        self.entries_map(is_session)
            .get(origin)
            .map(|entries| Self::entries_usage(entries))
            .unwrap_or(0)
    }

    fn map_usage(map: &HashMap<String, Vec<(String, String)>>) -> usize {
        map.values().map(|entries| Self::entries_usage(entries)).sum()
    }

    fn entries_usage(entries: &[(String, String)]) -> usize {
        entries.iter().map(|(k, v)| k.len() + v.len()).sum()
    }

    fn entries_map(&self, is_session: bool) -> &HashMap<String, Vec<(String, String)>> {
        if is_session {
            &self.session_entries
        } else {
            &self.local_entries
        }
    }

    /// Retrieves a mutable reference to the key-value list for given origin and storage type.
    pub fn get_entries_mut(
        &mut self,
        origin: &str,
        is_session: bool,
    ) -> &mut Vec<(String, String)> {
        let map = if is_session {
            &mut self.session_entries
        } else {
            &mut self.local_entries
        };
        map.entry(origin.to_string()).or_default()
    }

    /// Retrieves an immutable reference to the key-value list for given origin and storage type.
    pub fn get_entries(&self, origin: &str, is_session: bool) -> Option<&Vec<(String, String)>> {
        self.entries_map(is_session).get(origin)
    }

    /// Reads one stored value.
    pub fn get_entry(&self, origin: &str, is_session: bool, key: &str) -> Option<String> {
        self.get_entries(origin, is_session)
            .and_then(|entries| entries.iter().find(|(k, _)| k == key))
            .map(|(_, v)| v.clone())
    }

    /// Stores one entry, evicting old entries to stay inside the quota.
    ///
    /// A capped out backend keeps the newest write and drops history; only a value larger
    /// than the per-value cap, or a quota so small that eviction cannot help, is refused.
    pub fn set_entry(
        &mut self,
        origin: &str,
        is_session: bool,
        key: &str,
        value: &str,
    ) -> Result<(), QuotaError> {
        if value.len() > self.max_value_bytes {
            self.counters.add_quota_rejections(1);
            return Err(QuotaError::ValueTooLarge);
        }

        let entry_len = key.len() + value.len();
        let previous_len = self
            .get_entry(origin, is_session, key)
            .map(|v| key.len() + v.len())
            .unwrap_or(0);
        let projected = self.usage_bytes() + entry_len - previous_len;

        if projected > self.quota_bytes {
            self.evict_for(projected - self.quota_bytes, origin, is_session, key);
            let after = self.usage_bytes() + entry_len - previous_len;
            if after > self.quota_bytes {
                self.counters.add_quota_rejections(1);
                return Err(QuotaError::TotalQuotaExceeded);
            }
        }

        let entries = self.get_entries_mut(origin, is_session);
        if let Some(existing) = entries.iter_mut().find(|(k, _)| k == key) {
            existing.1 = value.to_string();
        } else {
            entries.push((key.to_string(), value.to_string()));
        }
        Ok(())
    }

    /// Removes one entry.
    pub fn remove_entry(&mut self, origin: &str, is_session: bool, key: &str) {
        let entries = self.get_entries_mut(origin, is_session);
        entries.retain(|(k, _)| k != key);
    }

    /// Evicts oldest entries until at least `needed` bytes are free.
    ///
    /// The writing origin's oldest entries go first (a page trims its own history), then
    /// the oldest entries of every other origin and storage type.
    fn evict_for(&mut self, needed: usize, origin: &str, is_session: bool, keep_key: &str) {
        let mut freed = 0;
        freed += self.evict_from_origin(origin, is_session, keep_key, needed);

        while freed < needed {
            let before = freed;
            freed += self.evict_globally(needed - freed, origin, keep_key);
            if freed == before {
                return;
            }
        }
    }

    fn evict_from_origin(
        &mut self,
        origin: &str,
        is_session: bool,
        keep_key: &str,
        needed: usize,
    ) -> usize {
        let mut freed = 0;
        let Some(entries) = (if is_session {
            self.session_entries.get_mut(origin)
        } else {
            self.local_entries.get_mut(origin)
        }) else {
            return 0;
        };
        while freed < needed {
            let Some(pos) = entries
                .iter()
                .position(|(k, _)| k.as_str() != keep_key)
            else {
                break;
            };
            let (k, v) = entries.remove(pos);
            freed += k.len() + v.len();
        }
        freed
    }

    fn evict_globally(&mut self, needed: usize, keep_origin: &str, keep_key: &str) -> usize {
        let mut freed = 0;
        for is_session in [false, true] {
            if freed >= needed {
                break;
            }
            let map = if is_session {
                &mut self.session_entries
            } else {
                &mut self.local_entries
            };
            let origins: Vec<String> = map.keys().cloned().collect();
            for origin in origins {
                if freed >= needed {
                    break;
                }
                let Some(entries) = map.get_mut(&origin) else {
                    continue;
                };
                let protect = if origin == keep_origin {
                    Some(keep_key)
                } else {
                    None
                };
                while freed < needed {
                    let Some(pos) = entries
                        .iter()
                        .position(|(k, _)| Some(k.as_str()) != protect)
                    else {
                        break;
                    };
                    let (k, v) = entries.remove(pos);
                    freed += k.len() + v.len();
                }
            }
        }
        self.counters.add_storage_bytes_evicted(freed as u64);
        freed
    }

    /// Clears all local and session storage across all origins.
    pub fn clear(&mut self) {
        self.local_entries.clear();
        self.session_entries.clear();
    }
}

/// Creates a new `Storage` JavaScript object for either `localStorage` or `sessionStorage`.
pub fn create_storage_object(
    vm: &mut Vm,
    backend: Rc<RefCell<StorageBackend>>,
    is_session: bool,
    current_origin: Rc<RefCell<String>>,
) -> Value {
    let storage = vm.new_object();
    let Value::Object(obj) = storage else { return storage };

    let (b, o) = (backend.clone(), current_origin.clone());
    vm.define_host_fn(obj, "getItem", 1, move |vm, _this, args, _| {
        let key = arg_str(vm, args, 0)?;
        let origin = o.borrow().clone();
        Ok(b.borrow().get_entry(&origin, is_session, &key).map(|v| js_str(&v)).unwrap_or(Value::Null))
    });
    let (b, o) = (backend.clone(), current_origin.clone());
    vm.define_host_fn(obj, "setItem", 2, move |vm, _this, args, _| {
        let key = arg_str(vm, args, 0)?;
        let val = arg_str(vm, args, 1)?;
        let origin = o.borrow().clone();
        let result = b.borrow_mut().set_entry(&origin, is_session, &key, &val);
        match result {
            Ok(()) => Ok(Value::Undefined),
            Err(e) => Err(vm.type_error(&format!("QuotaExceededError: storage write rejected ({})", e.label()))),
        }
    });
    let (b, o) = (backend.clone(), current_origin.clone());
    vm.define_host_fn(obj, "removeItem", 1, move |vm, _this, args, _| {
        let key = arg_str(vm, args, 0)?;
        let origin = o.borrow().clone();
        b.borrow_mut().remove_entry(&origin, is_session, &key);
        Ok(Value::Undefined)
    });
    let (b, o) = (backend.clone(), current_origin.clone());
    vm.define_host_fn(obj, "clear", 0, move |_vm, _this, _args, _| {
        let origin = o.borrow().clone();
        b.borrow_mut().get_entries_mut(&origin, is_session).clear();
        Ok(Value::Undefined)
    });
    let (b, o) = (backend.clone(), current_origin.clone());
    vm.define_host_fn(obj, "key", 1, move |vm, _this, args, _| {
        let index = vm.to_number(&arg(args, 0))?;
        let origin = o.borrow().clone();
        let backend = b.borrow();
        if index >= 0.0
            && let Some(entries) = backend.get_entries(&origin, is_session)
            && let Some(entry) = entries.get(index as usize)
        {
            return Ok(js_str(&entry.0));
        }
        Ok(Value::Null)
    });
    let length = vm.new_host_fn("get length", 0, move |_vm, _this, _args, _| {
        let origin = current_origin.borrow().clone();
        let len = backend.borrow().get_entries(&origin, is_session).map(|e| e.len()).unwrap_or(0);
        Ok(Value::Number(len as f64))
    });
    vm.define_host_accessor(obj, "length", Some(length), None);
    storage
}
