//! RFC 9111 private HTTP cache: freshness from `Cache-Control`, `Expires` and
//! `Last-Modified`, revalidation with `ETag` / `Last-Modified`, and LRU eviction bounded by
//! both an entry count and a byte budget, so heavy sites cannot grow it without limit.
//!
//! What it stores and for how long:
//!
//! * only reusable status codes (200, 203, 204, 300, 301, 308, 404, 405, 410, 414, 501);
//!   error codes only when the server gave an explicit lifetime;
//! * `no-store` and `Vary: *` are never stored; `no-cache` (and `max-age=0`) is stored only
//!   when it has a validator, and is revalidated on every use;
//! * lifetime is `max-age` (capped at a day), else `Expires - Date`, else a heuristic: 10% of
//!   the age since `Last-Modified`, or 5 minutes for static subresources. HTML documents and
//!   JSON with no explicit lifetime are never served from cache without revalidation, so a
//!   reload always shows the current page;
//! * bodies above [`DEFAULT_MAX_ENTRY_BYTES`] are not stored, and the total is kept under
//!   [`DEFAULT_MAX_BYTES`] by evicting stale entries first, then the least recently used.

use crate::response::Response;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Default byte budget for all cached bodies (48 MiB).
pub const DEFAULT_MAX_BYTES: usize = 48 * 1024 * 1024;

/// Largest single body the cache keeps (6 MiB); bigger responses are fetched every time.
pub const DEFAULT_MAX_ENTRY_BYTES: usize = 6 * 1024 * 1024;

/// Longest lifetime the cache grants (one day).
const MAX_TTL_SECS: i64 = 86_400;

/// Heuristic lifetime for static subresources that carry no freshness information.
const DEFAULT_SUBRESOURCE_TTL_SECS: i64 = 300;

#[derive(Debug, Clone)]
struct CacheEntry {
    response: Response,
    /// Unix seconds after which the entry must be revalidated before use.
    expires_at: i64,
    last_used: u64,
    size: usize,
    etag: Option<String>,
    last_modified: Option<String>,
}

impl CacheEntry {
    fn has_validator(&self) -> bool {
        self.etag.is_some() || self.last_modified.is_some()
    }
}

#[derive(Debug, Default)]
struct Inner {
    entries: HashMap<String, CacheEntry>,
    total_bytes: usize,
    tick: u64,
}

impl Inner {
    fn remove(&mut self, url: &str) -> Option<CacheEntry> {
        let entry = self.entries.remove(url)?;
        self.total_bytes -= entry.size;
        Some(entry)
    }

    fn touch(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }
}

/// What the cache holds for a URL.
#[derive(Debug, Clone)]
pub enum Lookup {
    /// A fresh response that can be used as is.
    Fresh(Response),
    /// An expired response that can be revalidated with these request headers; send them,
    /// and on `304 Not Modified` call [`ResourceCache::revalidated`].
    Stale {
        /// Value for `If-None-Match`.
        if_none_match: Option<String>,
        /// Value for `If-Modified-Since`.
        if_modified_since: Option<String>,
    },
    /// Nothing usable.
    Miss,
}

/// Thread-safe private HTTP cache shared by the page loader and `fetch`/XHR.
#[derive(Debug)]
pub struct ResourceCache {
    inner: Mutex<Inner>,
    disk: Mutex<Option<std::sync::Arc<crate::disk_cache::DiskResourceCache>>>,
    max_entries: usize,
    max_bytes: usize,
    max_entry_bytes: usize,
}

impl Default for ResourceCache {
    fn default() -> Self {
        Self::new(512)
    }
}

/// Current time in Unix seconds.
fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn directive_value<'a>(cc: &'a str, name: &str) -> Option<&'a str> {
    cc.split(',').find_map(|part| {
        let part = part.trim();
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim().trim_matches('"'))
    })
}

fn has_directive(cc: &str, name: &str) -> bool {
    directive_value(cc, name).is_some()
}

fn status_is_cacheable(status: u16) -> bool {
    matches!(status, 200 | 203 | 204 | 300 | 301 | 308 | 404 | 405 | 410 | 414 | 501)
}

fn status_is_heuristically_cacheable(status: u16) -> bool {
    matches!(status, 200 | 203 | 204 | 300 | 301 | 308 | 410)
}

/// True for responses that are whole pages or API data rather than static subresources.
fn is_document_like(response: &Response) -> bool {
    let mime = response
        .mime_type
        .as_deref()
        .or_else(|| response.headers.get("content-type").map(String::as_str))
        .unwrap_or("")
        .to_ascii_lowercase();
    mime.starts_with("text/html")
        || mime.starts_with("application/xhtml")
        || mime.contains("json")
        || mime.starts_with("text/plain")
}

/// Lifetime in seconds granted to `response` received at `now`, or `None` when it must not
/// be stored. `Some(0)` means "store, but revalidate before every use".
fn freshness_lifetime(response: &Response, now: i64) -> Option<i64> {
    if !status_is_cacheable(response.status) {
        return None;
    }
    if response
        .headers
        .get("vary")
        .is_some_and(|v| v.split(',').any(|p| p.trim() == "*"))
    {
        return None;
    }
    let has_validator =
        response.headers.contains_key("etag") || response.headers.contains_key("last-modified");
    let cc = response.headers.get("cache-control").map(String::as_str).unwrap_or("");
    if has_directive(cc, "no-store") {
        return None;
    }
    if has_directive(cc, "no-cache") {
        return has_validator.then_some(0);
    }
    if let Some(max_age) = directive_value(cc, "max-age") {
        return match max_age.parse::<i64>() {
            Ok(n) if n > 0 => Some(n.min(MAX_TTL_SECS)),
            // Zero, negative or malformed: stale at once (RFC 9111 §4.2.1).
            _ => has_validator.then_some(0),
        };
    }
    let date = response
        .headers
        .get("date")
        .and_then(|d| crate::cookie::parse_cookie_date(d))
        .unwrap_or(now);
    if let Some(expires) = response.headers.get("expires") {
        return match crate::cookie::parse_cookie_date(expires) {
            Some(at) if at > date => Some((at - date).min(MAX_TTL_SECS)),
            _ => has_validator.then_some(0),
        };
    }
    // Heuristic freshness (RFC 9111 §4.2.2).
    if !status_is_heuristically_cacheable(response.status) {
        return None;
    }
    if is_document_like(response) {
        return has_validator.then_some(0);
    }
    if let Some(lm) = response
        .headers
        .get("last-modified")
        .and_then(|d| crate::cookie::parse_cookie_date(d))
        && lm < date
    {
        return Some(((date - lm) / 10).clamp(1, MAX_TTL_SECS));
    }
    Some(DEFAULT_SUBRESOURCE_TTL_SECS)
}

/// True when `response` is explicitly safe to reuse across cookie-bearing GETs of a page
/// (`Cache-Control: public` or positive `max-age` without `private`/`no-store`/`no-cache`/`Vary: Cookie`).
pub fn is_public_cacheable(response: &Response) -> bool {
    if !(200..300).contains(&response.status) {
        return false;
    }
    if response
        .headers
        .get("vary")
        .is_some_and(|v| v.to_ascii_lowercase().contains("cookie"))
    {
        return false;
    }
    let Some(cc) = response.headers.get("cache-control") else {
        return false;
    };
    if has_directive(cc, "no-store") || has_directive(cc, "no-cache") || has_directive(cc, "private") {
        return false;
    }
    match directive_value(cc, "max-age") {
        Some(v) => v.parse::<i64>().is_ok_and(|n| n > 0),
        None => has_directive(cc, "public") || has_directive(cc, "immutable"),
    }
}

impl ResourceCache {
    /// Creates a cache holding at most `max_entries` responses and the default byte budget.
    pub fn new(max_entries: usize) -> Self {
        Self::with_limits(max_entries, DEFAULT_MAX_BYTES, DEFAULT_MAX_ENTRY_BYTES)
    }

    /// Creates a cache with explicit entry, total byte and per-entry byte limits.
    pub fn with_limits(max_entries: usize, max_bytes: usize, max_entry_bytes: usize) -> Self {
        let max_bytes = max_bytes.max(1);
        Self {
            inner: Mutex::new(Inner::default()),
            disk: Mutex::new(None),
            max_entries: max_entries.max(1),
            max_bytes,
            max_entry_bytes: max_entry_bytes.min(max_bytes),
        }
    }

    /// Attaches a persistent RFC 9111 `DiskResourceCache` directory so hits/stores survive restarts.
    pub fn attach_disk_cache(
        &self,
        root_dir: &std::path::Path,
    ) -> Result<(), crate::disk_cache::DiskCacheError> {
        let cache = crate::disk_cache::DiskResourceCache::open_default(root_dir)?;
        *self.disk.lock().unwrap_or_else(|p| p.into_inner()) = Some(std::sync::Arc::new(cache));
        Ok(())
    }

    /// Returns the attached persistent disk cache, if any.
    pub fn disk_cache(&self) -> Option<std::sync::Arc<crate::disk_cache::DiskResourceCache>> {
        self.disk.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Retrieves a fresh cached response by canonical URL string.
    pub fn get(&self, url: &str) -> Option<Response> {
        match self.lookup_at(url, now_secs()) {
            Lookup::Fresh(response) => Some(response),
            _ => None,
        }
    }

    /// Retrieves a fresh public-cacheable response (safe to share when `Cookie` is sent).
    pub fn get_public(&self, url: &str) -> Option<Response> {
        self.get(url).filter(is_public_cacheable)
    }

    /// Looks a URL up as of now.
    pub fn lookup(&self, url: &str) -> Lookup {
        self.lookup_at(url, now_secs())
    }

    /// Looks a URL up as of `now` (Unix seconds). A fresh hit counts as a use for LRU.
    pub fn lookup_at(&self, url: &str, now: i64) -> Lookup {
        {
            let mut inner = self.lock();
            let tick = inner.touch();
            if let Some(entry) = inner.entries.get_mut(url) {
                if now < entry.expires_at {
                    entry.last_used = tick;
                    return Lookup::Fresh(entry.response.clone());
                }
                if entry.has_validator() {
                    return Lookup::Stale {
                        if_none_match: entry.etag.clone(),
                        if_modified_since: entry.last_modified.clone(),
                    };
                }
                inner.remove(url);
            }
        }
        if let Some(disk) = self.disk_cache() {
            match disk.lookup_at(url, &[], now) {
                crate::disk_cache::DiskLookup::Fresh(hit) => {
                    self.insert_memory_only(url.to_string(), hit.response.clone(), now);
                    return Lookup::Fresh(hit.response);
                }
                crate::disk_cache::DiskLookup::Stale {
                    if_none_match,
                    if_modified_since,
                    ..
                } => {
                    return Lookup::Stale {
                        if_none_match,
                        if_modified_since,
                    };
                }
                crate::disk_cache::DiskLookup::Miss => {}
            }
        }
        Lookup::Miss
    }

    /// Returns stored `ETag` or `Last-Modified` validators for conditional revalidation.
    pub fn validators(&self, url: &str) -> (Option<String>, Option<String>) {
        let inner = self.lock();
        match inner.entries.get(url) {
            Some(e) => (e.etag.clone(), e.last_modified.clone()),
            None => (None, None),
        }
    }

    /// Applies a `304 Not Modified` answer to a stale entry and returns the stored response
    /// with its headers updated, or `None` when nothing is stored for `url`.
    pub fn revalidated(&self, url: &str, not_modified: &Response) -> Option<Response> {
        self.revalidated_at(url, not_modified, now_secs())
    }

    /// [`ResourceCache::revalidated`] as of `now` (Unix seconds).
    pub fn revalidated_at(&self, url: &str, not_modified: &Response, now: i64) -> Option<Response> {
        let mut inner = self.lock();
        let tick = inner.touch();
        let entry = inner.entries.get_mut(url)?;
        for (name, value) in &not_modified.headers {
            if matches!(
                name.as_str(),
                "cache-control" | "expires" | "date" | "etag" | "last-modified" | "vary"
            ) {
                entry.response.headers.insert(name.clone(), value.clone());
            }
        }
        if let Some(etag) = not_modified.headers.get("etag") {
            entry.etag = Some(etag.clone());
        }
        if let Some(lm) = not_modified.headers.get("last-modified") {
            entry.last_modified = Some(lm.clone());
        }
        match freshness_lifetime(&entry.response, now) {
            Some(ttl) => {
                entry.expires_at = now.saturating_add(ttl);
                entry.last_used = tick;
                Some(entry.response.clone())
            }
            None => inner.remove(url).map(|e| e.response),
        }
    }

    /// Inserts a response if HTTP caching rules allow it, evicting stale and then
    /// least-recently-used entries to stay inside the entry and byte budgets.
    pub fn insert(&self, url: String, response: Response) {
        self.insert_at(url, response, now_secs());
    }

    /// [`ResourceCache::insert`] as of `now` (Unix seconds).
    pub fn insert_at(&self, url: String, response: Response, now: i64) {
        if let Some(disk) = self.disk_cache() {
            let _ = disk.store_at(&url, &[], response.clone(), now);
        }
        self.insert_memory_only(url, response, now);
    }

    fn insert_memory_only(&self, url: String, response: Response, now: i64) {
        let mut inner = self.lock();
        inner.remove(&url);
        let Some(ttl) = freshness_lifetime(&response, now) else {
            return;
        };
        let size = response.body.len() + url.len() + 256;
        if size > self.max_entry_bytes {
            return;
        }
        while !inner.entries.is_empty()
            && (inner.entries.len() >= self.max_entries || inner.total_bytes + size > self.max_bytes)
        {
            // Stale entries without a validator go first, then stale ones with a validator,
            // then the least recently used.
            let victim = inner
                .entries
                .iter()
                .min_by_key(|(_, e)| (now < e.expires_at, e.has_validator(), e.last_used))
                .map(|(k, _)| k.clone());
            match victim {
                Some(key) => {
                    inner.remove(&key);
                }
                None => break,
            }
        }
        let tick = inner.touch();
        let etag = response.headers.get("etag").cloned();
        let last_modified = response.headers.get("last-modified").cloned();
        inner.total_bytes += size;
        inner.entries.insert(
            url,
            CacheEntry {
                response,
                expires_at: now.saturating_add(ttl),
                last_used: tick,
                size,
                etag,
                last_modified,
            },
        );
    }

    /// Removes one URL.
    pub fn remove(&self, url: &str) {
        self.lock().remove(url);
    }

    /// Clears all entries from the cache.
    pub fn clear(&self) {
        let mut inner = self.lock();
        inner.entries.clear();
        inner.total_bytes = 0;
    }

    /// Returns the number of cached items.
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    /// Returns true if the cache contains no items.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes the cache currently accounts for (bodies plus a small per-entry overhead).
    pub fn total_bytes(&self) -> usize {
        self.lock().total_bytes
    }
}
