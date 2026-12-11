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

/// One storage area: origin key -> ordered `(key, value)` entries, oldest first.
pub type StorageArea = HashMap<String, Vec<(String, String)>>;

/// The `localStorage` area of a browsing profile.
///
/// Every non-private tab of a profile shares one of these, so a value written in one tab is
/// seen by every other tab of the same origin, and it survives a tab being frozen to save
/// memory. It can also be written to and read back from disk.
#[derive(Debug, Default)]
pub struct LocalStore {
    area: StorageArea,
    version: u64,
}

const LOCAL_STORE_HEADER: &str = "NIRVANA-LOCALSTORAGE 1";

impl LocalStore {
    /// Creates an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Bumped on every change; lets callers skip writing an unchanged store to disk.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Read-only view of every origin's entries.
    pub fn area(&self) -> &StorageArea {
        &self.area
    }

    fn touch(&mut self) {
        self.version = self.version.wrapping_add(1);
    }

    /// Serializes every origin's entries to a line-based text format.
    ///
    /// Origins are written in sorted order so the output is stable; keys keep their
    /// insertion order, which `key(i)` depends on.
    pub fn to_persistent_string(&self) -> String {
        let mut out = String::from(LOCAL_STORE_HEADER);
        out.push('\n');
        let mut origins: Vec<&String> = self.area.keys().collect();
        origins.sort();
        for origin in origins {
            for (k, v) in &self.area[origin] {
                out.push_str(&escape(origin));
                out.push('\t');
                out.push_str(&escape(k));
                out.push('\t');
                out.push_str(&escape(v));
                out.push('\n');
            }
        }
        out
    }

    /// Loads entries written by [`LocalStore::to_persistent_string`], replacing nothing that
    /// is not in the data. Returns how many entries were loaded; malformed lines are skipped
    /// and unknown formats load nothing.
    pub fn load_persistent_str(&mut self, data: &str) -> usize {
        let mut lines = data.lines();
        if lines.next() != Some(LOCAL_STORE_HEADER) {
            return 0;
        }
        let mut loaded = 0;
        for line in lines {
            let mut parts = line.split('\t');
            let (Some(o), Some(k), Some(v), None) = (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let (Some(origin), Some(key), Some(value)) = (unescape(o), unescape(k), unescape(v)) else {
                continue;
            };
            if origin.is_empty() || value.len() > DEFAULT_MAX_VALUE_BYTES {
                continue;
            }
            let entries = self.area.entry(origin).or_default();
            if let Some(existing) = entries.iter_mut().find(|(ek, _)| *ek == key) {
                existing.1 = value;
            } else {
                entries.push((key, value));
            }
            loaded += 1;
        }
        if loaded > 0 {
            self.touch();
        }
        loaded
    }

    /// Removes every origin's entries.
    pub fn clear(&mut self) {
        if !self.area.is_empty() {
            self.area.clear();
            self.touch();
        }
    }

    /// Removes every origin whose storage key belongs to `host` or one of its subdomains.
    pub fn clear_site(&mut self, host: &str) {
        let host = host.trim_start_matches("www.").to_ascii_lowercase();
        let before = self.area.len();
        self.area.retain(|origin, _| {
            let origin_host = origin
                .split("://")
                .nth(1)
                .unwrap_or(origin)
                .split(':')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            !(origin_host == host || origin_host.ends_with(&format!(".{host}")))
        });
        if self.area.len() != before {
            self.touch();
        }
    }
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' => out.push_str("%25"),
            '\t' => out.push_str("%09"),
            '\n' => out.push_str("%0A"),
            '\r' => out.push_str("%0D"),
            _ => out.push(c),
        }
    }
    out
}

fn unescape(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let code = rest.get(i + 1..i + 3)?;
        out.push(match code {
            "25" => '%',
            "09" => '\t',
            "0A" => '\n',
            "0D" => '\r',
            _ => return None,
        });
        rest = &rest[i + 3..];
    }
    out.push_str(rest);
    Some(out)
}

/// Origin-partitioned Web Storage backend for one tab.
///
/// `sessionStorage` lives in the backend itself, so it belongs to one tab. `localStorage`
/// lives in a [`LocalStore`] that several backends can share (see
/// [`StorageBackend::with_local_store`]).
#[derive(Debug, Clone)]
pub struct StorageBackend {
    local: Rc<RefCell<LocalStore>>,
    session: StorageArea,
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
    /// Creates a new empty storage backend with its own `localStorage` and default quotas.
    pub fn new() -> Self {
        Self::with_local_store(Rc::new(RefCell::new(LocalStore::new())))
    }

    /// Creates a backend whose `localStorage` is the shared `local` store.
    pub fn with_local_store(local: Rc<RefCell<LocalStore>>) -> Self {
        Self {
            local,
            session: HashMap::new(),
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

    /// The shared `localStorage` store behind this backend.
    pub fn local_store(&self) -> Rc<RefCell<LocalStore>> {
        self.local.clone()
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

    /// Returns the bytes retained by `localStorage` (all origins) and this tab's
    /// `sessionStorage`.
    pub fn usage_bytes(&self) -> usize {
        area_usage(&self.local.borrow().area) + area_usage(&self.session)
    }

    /// Returns the bytes retained for one origin and storage type.
    pub fn origin_usage(&self, origin: &str, is_session: bool) -> usize {
        self.with_area(is_session, |area| area.get(origin).map(|e| entries_usage(e)).unwrap_or(0))
    }

    fn with_area<R>(&self, is_session: bool, f: impl FnOnce(&StorageArea) -> R) -> R {
        if is_session {
            f(&self.session)
        } else {
            f(&self.local.borrow().area)
        }
    }

    fn with_area_mut<R>(&mut self, is_session: bool, f: impl FnOnce(&mut StorageArea) -> R) -> R {
        if is_session {
            f(&mut self.session)
        } else {
            let mut local = self.local.borrow_mut();
            local.touch();
            f(&mut local.area)
        }
    }

    /// Returns a copy of the key-value list for an origin and storage type.
    pub fn get_entries(&self, origin: &str, is_session: bool) -> Option<Vec<(String, String)>> {
        self.with_area(is_session, |area| area.get(origin).cloned())
    }

    /// Number of keys stored for an origin (`storage.length`).
    pub fn entry_count(&self, origin: &str, is_session: bool) -> usize {
        self.with_area(is_session, |area| area.get(origin).map_or(0, Vec::len))
    }

    /// The `index`-th key stored for an origin (`storage.key(index)`).
    pub fn key_at(&self, origin: &str, is_session: bool, index: usize) -> Option<String> {
        self.with_area(is_session, |area| area.get(origin)?.get(index).map(|(k, _)| k.clone()))
    }

    /// Reads one stored value.
    pub fn get_entry(&self, origin: &str, is_session: bool, key: &str) -> Option<String> {
        self.with_area(is_session, |area| {
            area.get(origin)?.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
        })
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

        self.with_area_mut(is_session, |area| {
            let entries = area.entry(origin.to_string()).or_default();
            if let Some(existing) = entries.iter_mut().find(|(k, _)| k == key) {
                existing.1 = value.to_string();
            } else {
                entries.push((key.to_string(), value.to_string()));
            }
        });
        Ok(())
    }

    /// Removes one entry.
    pub fn remove_entry(&mut self, origin: &str, is_session: bool, key: &str) {
        if self.get_entry(origin, is_session, key).is_none() {
            return;
        }
        self.with_area_mut(is_session, |area| {
            if let Some(entries) = area.get_mut(origin) {
                entries.retain(|(k, _)| k != key);
                if entries.is_empty() {
                    area.remove(origin);
                }
            }
        });
    }

    /// Removes every entry of one origin and storage type (`storage.clear()`).
    pub fn clear_origin(&mut self, origin: &str, is_session: bool) {
        if self.entry_count(origin, is_session) == 0 {
            return;
        }
        self.with_area_mut(is_session, |area| {
            area.remove(origin);
        });
    }

    /// Evicts oldest entries until at least `needed` bytes are free.
    ///
    /// The writing origin's oldest entries go first (a page trims its own history), then
    /// the oldest entries of every other origin and storage type.
    fn evict_for(&mut self, needed: usize, origin: &str, is_session: bool, keep_key: &str) {
        let mut freed = self.with_area_mut(is_session, |area| {
            evict_entries(area.get_mut(origin), Some(keep_key), needed)
        });
        for area_is_session in [false, true] {
            if freed >= needed {
                break;
            }
            let protect_origin = (area_is_session == is_session).then_some(origin);
            freed += self.with_area_mut(area_is_session, |area| {
                let mut origins: Vec<String> = area.keys().cloned().collect();
                origins.sort();
                let mut got = 0;
                for o in origins {
                    if freed + got >= needed {
                        break;
                    }
                    let protect = (Some(o.as_str()) == protect_origin).then_some(keep_key);
                    got += evict_entries(area.get_mut(&o), protect, needed - freed - got);
                }
                area.retain(|_, entries| !entries.is_empty());
                got
            });
        }
        self.counters.add_storage_bytes_evicted(freed as u64);
    }

    /// Clears this tab's `sessionStorage` and the (possibly shared) `localStorage`.
    pub fn clear(&mut self) {
        self.session.clear();
        self.local.borrow_mut().clear();
    }
}

fn evict_entries(entries: Option<&mut Vec<(String, String)>>, protect: Option<&str>, needed: usize) -> usize {
    let Some(entries) = entries else { return 0 };
    let mut freed = 0;
    while freed < needed {
        let Some(pos) = entries.iter().position(|(k, _)| Some(k.as_str()) != protect) else {
            break;
        };
        let (k, v) = entries.remove(pos);
        freed += k.len() + v.len();
    }
    freed
}

fn area_usage(area: &StorageArea) -> usize {
    area.values().map(|entries| entries_usage(entries)).sum()
}

fn entries_usage(entries: &[(String, String)]) -> usize {
    entries.iter().map(|(k, v)| k.len() + v.len()).sum()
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
        b.borrow_mut().clear_origin(&origin, is_session);
        Ok(Value::Undefined)
    });
    let (b, o) = (backend.clone(), current_origin.clone());
    vm.define_host_fn(obj, "key", 1, move |vm, _this, args, _| {
        let index = vm.to_number(&arg(args, 0))?;
        let origin = o.borrow().clone();
        if index >= 0.0
            && let Some(key) = b.borrow().key_at(&origin, is_session, index as usize)
        {
            return Ok(js_str(&key));
        }
        Ok(Value::Null)
    });
    let length = vm.new_host_fn("get length", 0, move |_vm, _this, _args, _| {
        let origin = current_origin.borrow().clone();
        let len = backend.borrow().entry_count(&origin, is_session);
        Ok(Value::Number(len as f64))
    });
    vm.define_host_accessor(obj, "length", Some(length), None);
    storage
}
