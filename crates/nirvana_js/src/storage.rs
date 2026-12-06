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

use boa_engine::native_function::NativeFunction;
use boa_engine::object::ObjectInitializer;
use boa_engine::property::Attribute;
use boa_engine::{js_string, Context, JsArgs, JsNativeError, JsObject, JsValue};
use boa_gc::{Finalize, Trace};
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

/// Capture struct for Boa NativeFunctions managing Web Storage.
#[derive(Clone, Trace, Finalize)]
pub struct StorageCapture {
    #[unsafe_ignore_trace]
    pub backend: Rc<RefCell<StorageBackend>>,
    pub is_session: bool,
    #[unsafe_ignore_trace]
    pub current_origin: Rc<RefCell<String>>,
}

/// Builds the `QuotaExceededError` raised by `setItem` on a refused write.
fn quota_error(err: QuotaError) -> boa_engine::JsError {
    JsNativeError::typ()
        .with_message(format!("QuotaExceededError: storage write rejected ({})", err.label()))
        .into()
}

/// Creates a new `Storage` JavaScript object for either `localStorage` or `sessionStorage`.
pub fn create_storage_object(
    context: &mut Context,
    backend: Rc<RefCell<StorageBackend>>,
    is_session: bool,
    current_origin: Rc<RefCell<String>>,
) -> Result<JsObject, boa_engine::JsError> {
    let realm = context.realm().clone();

    let cap_get = StorageCapture {
        backend: backend.clone(),
        is_session,
        current_origin: current_origin.clone(),
    };
    let get_item_fn = NativeFunction::from_copy_closure_with_captures(
        |_this, args, cap, ctx| {
            let key = args.get_or_undefined(0).to_string(ctx)?;
            let key_str = key.to_std_string_escaped();
            let origin = cap.current_origin.borrow().clone();
            let backend = cap.backend.borrow();
            if let Some(val) = backend.get_entry(&origin, cap.is_session, &key_str) {
                return Ok(JsValue::from(js_string!(val.as_str())));
            }
            Ok(JsValue::null())
        },
        cap_get,
    );

    let cap_set = StorageCapture {
        backend: backend.clone(),
        is_session,
        current_origin: current_origin.clone(),
    };
    let set_item_fn = NativeFunction::from_copy_closure_with_captures(
        |_this, args, cap, ctx| {
            let key = args.get_or_undefined(0).to_string(ctx)?;
            let key_str = key.to_std_string_escaped();
            let val = args.get_or_undefined(1).to_string(ctx)?;
            let val_str = val.to_std_string_escaped();
            let origin = cap.current_origin.borrow().clone();
            let mut backend = cap.backend.borrow_mut();
            backend
                .set_entry(&origin, cap.is_session, &key_str, &val_str)
                .map_err(quota_error)?;
            Ok(JsValue::undefined())
        },
        cap_set,
    );

    let cap_rem = StorageCapture {
        backend: backend.clone(),
        is_session,
        current_origin: current_origin.clone(),
    };
    let remove_item_fn = NativeFunction::from_copy_closure_with_captures(
        |_this, args, cap, ctx| {
            let key = args.get_or_undefined(0).to_string(ctx)?;
            let key_str = key.to_std_string_escaped();
            let origin = cap.current_origin.borrow().clone();
            cap.backend
                .borrow_mut()
                .remove_entry(&origin, cap.is_session, &key_str);
            Ok(JsValue::undefined())
        },
        cap_rem,
    );

    let cap_clear = StorageCapture {
        backend: backend.clone(),
        is_session,
        current_origin: current_origin.clone(),
    };
    let clear_fn = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, cap, _ctx| {
            let origin = cap.current_origin.borrow().clone();
            let mut backend = cap.backend.borrow_mut();
            let entries = backend.get_entries_mut(&origin, cap.is_session);
            entries.clear();
            Ok(JsValue::undefined())
        },
        cap_clear,
    );

    let cap_key = StorageCapture {
        backend: backend.clone(),
        is_session,
        current_origin: current_origin.clone(),
    };
    let key_fn = NativeFunction::from_copy_closure_with_captures(
        |_this, args, cap, ctx| {
            let index_val = args.get_or_undefined(0).to_numeric_number(ctx)?;
            let index = index_val as usize;
            let origin = cap.current_origin.borrow().clone();
            let backend = cap.backend.borrow();
            if let Some(entries) = backend.get_entries(&origin, cap.is_session)
                && index < entries.len()
            {
                return Ok(JsValue::from(js_string!(entries[index].0.as_str())));
            }
            Ok(JsValue::null())
        },
        cap_key,
    );

    let cap_len = StorageCapture {
        backend,
        is_session,
        current_origin,
    };
    let length_fn = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, cap, _ctx| {
            let origin = cap.current_origin.borrow().clone();
            let backend = cap.backend.borrow();
            let len = backend
                .get_entries(&origin, cap.is_session)
                .map(|e| e.len())
                .unwrap_or(0);
            Ok(JsValue::from(len as i32))
        },
        cap_len,
    );

    let length_getter_js = length_fn.to_js_function(&realm);

    let storage_obj = ObjectInitializer::new(context)
        .function(get_item_fn, js_string!("getItem"), 1)
        .function(set_item_fn, js_string!("setItem"), 2)
        .function(remove_item_fn, js_string!("removeItem"), 1)
        .function(clear_fn, js_string!("clear"), 0)
        .function(key_fn, js_string!("key"), 1)
        .accessor(
            js_string!("length"),
            Some(length_getter_js),
            None,
            Attribute::READONLY,
        )
        .build();

    Ok(storage_obj)
}
