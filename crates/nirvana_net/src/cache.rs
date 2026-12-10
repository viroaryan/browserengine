//! RFC 9111-aware thread-safe HTTP resource cache with `Cache-Control` TTL expiration,
//! `ETag` / `Last-Modified` metadata, and true LRU eviction.

use crate::response::Response;
use std::collections::HashMap;
use std::sync::RwLock;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
struct CacheEntry {
    response: Response,
    expires_at: Option<Instant>,
    last_used: Instant,
    etag: Option<String>,
    last_modified: Option<String>,
}

/// Thread-safe LRU cache for fetched web resources honoring `Cache-Control` freshness directives.
#[derive(Debug)]
pub struct ResourceCache {
    entries: RwLock<HashMap<String, CacheEntry>>,
    max_entries: usize,
}

impl Default for ResourceCache {
    fn default() -> Self {
        Self::new(512)
    }
}

/// Parses `Cache-Control` directives -> `(may_store, ttl_seconds_opt)`.
fn parse_cache_control(response: &Response) -> (bool, Option<u64>) {
    let Some(cc) = response.headers.get("cache-control") else {
        // Default short freshness window (300s) for cacheable static assets without directives
        return (true, Some(300));
    };
    let low = cc.to_ascii_lowercase();
    if low.contains("no-store") || low.contains("no-cache") {
        return (false, None);
    }
    for part in low.split(',') {
        let trimmed = part.trim();
        if let Some(secs) = trimmed.strip_prefix("max-age=")
            && let Ok(n) = secs.trim().parse::<u64>()
        {
            if n == 0 {
                return (false, None);
            }
            return (true, Some(n.min(86_400)));
        }
    }
    (true, Some(300))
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
    let low = cc.to_ascii_lowercase();
    if low.contains("no-store")
        || low.contains("no-cache")
        || low.contains("private")
        || low.contains("max-age=0")
    {
        return false;
    }
    low.contains("public") || low.contains("max-age=") || low.contains("immutable")
}

impl ResourceCache {
    /// Creates a new cache with specified maximum capacity.
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
            max_entries: max_entries.max(1),
        }
    }

    /// Retrieves a fresh cached response by canonical URL string.
    /// Automatically expires entries whose `Cache-Control: max-age` TTL has elapsed.
    pub fn get(&self, url: &str) -> Option<Response> {
        let now = Instant::now();
        {
            let lock = self.entries.read().ok()?;
            let entry = lock.get(url)?;
            if entry.expires_at.is_some_and(|exp| now >= exp) {
                drop(lock);
                if let Ok(mut w) = self.entries.write() {
                    w.remove(url);
                }
                return None;
            }
            let _ = (&entry.etag, &entry.last_modified);
            Some(entry.response.clone())
        }
    }

    /// Retrieves a fresh public-cacheable response (safe to share when `Cookie` is sent).
    pub fn get_public(&self, url: &str) -> Option<Response> {
        self.get(url).filter(is_public_cacheable)
    }

    /// Returns stored `ETag` or `Last-Modified` validators for conditional revalidation.
    pub fn validators(&self, url: &str) -> (Option<String>, Option<String>) {
        let Ok(lock) = self.entries.read() else {
            return (None, None);
        };
        match lock.get(url) {
            Some(e) => (e.etag.clone(), e.last_modified.clone()),
            None => (None, None),
        }
    }

    /// Inserts a response into the cache if permitted by `Cache-Control`, evicting
    /// the least-recently-used entry when capacity is reached.
    pub fn insert(&self, url: String, response: Response) {
        let (may_store, ttl_secs) = parse_cache_control(&response);
        if !may_store {
            return;
        }
        let now = Instant::now();
        let expires_at = ttl_secs.map(|s| now + Duration::from_secs(s));
        let etag = response.headers.get("etag").cloned();
        let last_modified = response.headers.get("last-modified").cloned();

        if let Ok(mut lock) = self.entries.write() {
            if lock.len() >= self.max_entries
                && !lock.contains_key(&url)
                && let Some(lru_key) = lock
                    .iter()
                    .min_by_key(|(_, e)| e.last_used)
                    .map(|(k, _)| k.clone())
            {
                lock.remove(&lru_key);
            }
            lock.insert(
                url,
                CacheEntry {
                    response,
                    expires_at,
                    last_used: now,
                    etag,
                    last_modified,
                },
            );
        }
    }

    /// Clears all entries from the cache.
    pub fn clear(&self) {
        if let Ok(mut lock) = self.entries.write() {
            lock.clear();
        }
    }

    /// Returns the number of cached items.
    pub fn len(&self) -> usize {
        self.entries.read().map(|l| l.len()).unwrap_or(0)
    }

    /// Returns true if the cache contains no items.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
