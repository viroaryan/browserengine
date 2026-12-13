//! W3C Service Worker `CacheStorage` & `Cache` API with RFC 9110 `Vary` matching and `NSDB` persistence.
//!
//! Used by both `globalThis.caches` on pages/workers and by Phase 6 `nirvana_sw` Service Workers
//! for offline-first caching (`caches.open`, `cache.put`, `cache.match`, `cache.matchAll`, `cache.delete`).
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use nirvana_url::Url;

use crate::key::StorageError;
use crate::wal::{BinReader, BinWriter, origin_dir_name, read_verified_snapshot, write_atomic_snapshot};

/// Request metadata stored as the key in a `Cache` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedRequest {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
}

impl CachedRequest {
    pub fn get(url: impl Into<String>) -> Self {
        Self { url: url.into(), method: "GET".into(), headers: Vec::new() }
    }

    pub fn new(url: impl Into<String>, method: impl Into<String>, headers: Vec<(String, String)>) -> Self {
        Self { url: url.into(), method: method.into().to_ascii_uppercase(), headers }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Stored HTTP Response inside a `Cache` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedResponse {
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl CachedResponse {
    pub fn new(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Self {
        Self {
            url: String::new(),
            status,
            status_text: default_status_text(status).to_string(),
            headers,
            body,
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn approx_bytes(&self) -> usize {
        self.url.len()
            + self.status_text.len()
            + self.body.len()
            + self.headers.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>()
            + 32
    }
}

fn default_status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "",
    }
}

/// W3C `CacheQueryOptions` (`ignoreSearch`, `ignoreMethod`, `ignoreVary`, `cacheName`).
#[derive(Debug, Clone, Default)]
pub struct CacheQueryOptions {
    pub ignore_search: bool,
    pub ignore_method: bool,
    pub ignore_vary: bool,
    pub cache_name: Option<String>,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    request: CachedRequest,
    response: CachedResponse,
}

#[derive(Debug, Clone, Default)]
struct NamedCache {
    entries: Vec<CacheEntry>,
}

impl NamedCache {
    fn put(&mut self, request: CachedRequest, mut response: CachedResponse) -> Result<(), StorageError> {
        if !request.method.eq_ignore_ascii_case("GET") {
            return Err(StorageError::DataError(format!(
                "Cache.put only supports GET requests (got '{}')",
                request.method
            )));
        }
        if response.status == 206 {
            return Err(StorageError::DataError(
                "Cache.put rejects 206 Partial Content responses".into(),
            ));
        }
        if let Some(vary) = response.header("vary")
            && vary.split(',').any(|f| f.trim() == "*")
        {
            return Err(StorageError::DataError("Cache.put rejects Vary: * responses".into()));
        }
        if response.url.is_empty() {
            response.url = request.url.clone();
        }
        let norm_url = normalize_url(&request.url, false);
        // Replace any existing entry with matching URL + Vary headers.
        self.entries.retain(|e| {
            !(normalize_url(&e.request.url, false) == norm_url
                && vary_matches(&request, &e.request, &e.response))
        });
        self.entries.push(CacheEntry { request, response });
        Ok(())
    }

    fn match_all(&self, request: Option<&CachedRequest>, opts: &CacheQueryOptions) -> Vec<CachedResponse> {
        self.entries
            .iter()
            .filter(|e| match request {
                None => true,
                Some(req) => entry_matches(req, e, opts),
            })
            .map(|e| e.response.clone())
            .collect()
    }

    fn delete(&mut self, request: &CachedRequest, opts: &CacheQueryOptions) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| !entry_matches(request, e, opts));
        self.entries.len() < before
    }

    fn keys(&self, request: Option<&CachedRequest>, opts: &CacheQueryOptions) -> Vec<CachedRequest> {
        self.entries
            .iter()
            .filter(|e| match request {
                None => true,
                Some(req) => entry_matches(req, e, opts),
            })
            .map(|e| e.request.clone())
            .collect()
    }

    fn approx_bytes(&self) -> usize {
        self.entries.iter().map(|e| e.request.url.len() + e.response.approx_bytes()).sum()
    }
}

fn normalize_url(raw: &str, ignore_search: bool) -> String {
    if let Ok(u) = Url::parse(raw) {
        let mut s = u.as_str();
        if let Some(hash_idx) = s.find('#') {
            s.truncate(hash_idx);
        }
        if ignore_search && let Some(q_idx) = s.find('?') {
            s.truncate(q_idx);
        }
        s
    } else {
        let mut s = raw.split('#').next().unwrap_or(raw);
        if ignore_search {
            s = s.split('?').next().unwrap_or(s);
        }
        s.to_string()
    }
}

fn vary_matches(incoming: &CachedRequest, stored_req: &CachedRequest, stored_resp: &CachedResponse) -> bool {
    let Some(vary) = stored_resp.header("vary") else {
        return true;
    };
    for field in vary.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if field == "*" {
            return false;
        }
        let a = incoming.header(field).unwrap_or("").trim();
        let b = stored_req.header(field).unwrap_or("").trim();
        if a != b {
            return false;
        }
    }
    true
}

fn entry_matches(req: &CachedRequest, entry: &CacheEntry, opts: &CacheQueryOptions) -> bool {
    if !opts.ignore_method && !req.method.eq_ignore_ascii_case("GET") {
        return false;
    }
    if !opts.ignore_method && !req.method.eq_ignore_ascii_case(&entry.request.method) {
        return false;
    }
    if normalize_url(&req.url, opts.ignore_search) != normalize_url(&entry.request.url, opts.ignore_search) {
        return false;
    }
    if !opts.ignore_vary && !vary_matches(req, &entry.request, &entry.response) {
        return false;
    }
    true
}

#[derive(Default)]
struct CacheInner {
    root_dir: Option<PathBuf>,
    /// origin -> (cache_name -> NamedCache)
    origins: HashMap<String, BTreeMap<String, NamedCache>>,
}

/// Thread-safe, origin-partitioned `CacheStorage` engine.
#[derive(Clone)]
pub struct CacheStorageEngine {
    inner: Arc<Mutex<CacheInner>>,
}

impl Default for CacheStorageEngine {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl CacheStorageEngine {
    pub fn in_memory() -> Self {
        Self { inner: Arc::new(Mutex::new(CacheInner::default())) }
    }

    pub fn persistent(root_dir: impl AsRef<Path>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(CacheInner {
                root_dir: Some(root_dir.as_ref().to_path_buf()),
                origins: HashMap::new(),
            })),
        }
    }

    fn origin_snapshot_path(root: &Path, origin: &str) -> PathBuf {
        root.join("caches").join(origin_dir_name(origin)).join("caches.nsdb")
    }

    fn ensure_loaded(st: &mut CacheInner, origin: &str) {
        if st.origins.contains_key(origin) {
            return;
        }
        let mut caches = BTreeMap::new();
        if let Some(ref root) = st.root_dir {
            let path = Self::origin_snapshot_path(root, origin);
            if let Ok(Some(bytes)) = read_verified_snapshot(&path)
                && let Ok(decoded) = decode_origin_caches(&bytes)
            {
                caches = decoded;
            }
        }
        st.origins.insert(origin.to_string(), caches);
    }

    fn persist_origin(st: &CacheInner, origin: &str) -> Result<(), StorageError> {
        if let Some(ref root) = st.root_dir
            && let Some(caches) = st.origins.get(origin)
        {
            let path = Self::origin_snapshot_path(root, origin);
            let bytes = encode_origin_caches(caches);
            write_atomic_snapshot(&path, &bytes)?;
        }
        Ok(())
    }

    pub fn open(&self, origin: &str, cache_name: &str) -> Result<(), StorageError> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        let map = st.origins.entry(origin.to_string()).or_default();
        if !map.contains_key(cache_name) {
            map.insert(cache_name.to_string(), NamedCache::default());
            Self::persist_origin(&st, origin)?;
        }
        Ok(())
    }

    pub fn has(&self, origin: &str, cache_name: &str) -> bool {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        st.origins.get(origin).is_some_and(|m| m.contains_key(cache_name))
    }

    pub fn delete_cache(&self, origin: &str, cache_name: &str) -> Result<bool, StorageError> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        let removed = st.origins.get_mut(origin).and_then(|m| m.remove(cache_name)).is_some();
        if removed {
            Self::persist_origin(&st, origin)?;
        }
        Ok(removed)
    }

    pub fn keys(&self, origin: &str) -> Vec<String> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        st.origins
            .get(origin)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn put(
        &self,
        origin: &str,
        cache_name: &str,
        request: CachedRequest,
        response: CachedResponse,
    ) -> Result<(), StorageError> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        let cache = st
            .origins
            .entry(origin.to_string())
            .or_default()
            .entry(cache_name.to_string())
            .or_default();
        cache.put(request, response)?;
        Self::persist_origin(&st, origin)
    }

    pub fn match_request(
        &self,
        origin: &str,
        request: &CachedRequest,
        opts: &CacheQueryOptions,
    ) -> Option<CachedResponse> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        let map = st.origins.get(origin)?;
        if let Some(ref cname) = opts.cache_name {
            return map.get(cname)?.match_all(Some(request), opts).into_iter().next();
        }
        for cache in map.values() {
            if let Some(resp) = cache.match_all(Some(request), opts).into_iter().next() {
                return Some(resp);
            }
        }
        None
    }

    pub fn cache_match_all(
        &self,
        origin: &str,
        cache_name: &str,
        request: Option<&CachedRequest>,
        opts: &CacheQueryOptions,
    ) -> Vec<CachedResponse> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        st.origins
            .get(origin)
            .and_then(|m| m.get(cache_name))
            .map(|c| c.match_all(request, opts))
            .unwrap_or_default()
    }

    pub fn cache_delete(
        &self,
        origin: &str,
        cache_name: &str,
        request: &CachedRequest,
        opts: &CacheQueryOptions,
    ) -> Result<bool, StorageError> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        let deleted = st
            .origins
            .get_mut(origin)
            .and_then(|m| m.get_mut(cache_name))
            .is_some_and(|c| c.delete(request, opts));
        if deleted {
            Self::persist_origin(&st, origin)?;
        }
        Ok(deleted)
    }

    pub fn cache_keys(
        &self,
        origin: &str,
        cache_name: &str,
        request: Option<&CachedRequest>,
        opts: &CacheQueryOptions,
    ) -> Vec<CachedRequest> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        st.origins
            .get(origin)
            .and_then(|m| m.get(cache_name))
            .map(|c| c.keys(request, opts))
            .unwrap_or_default()
    }

    pub fn origin_usage_bytes(&self, origin: &str) -> u64 {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        st.origins
            .get(origin)
            .map(|m| m.values().map(|c| c.approx_bytes() as u64).sum())
            .unwrap_or(0)
    }

    pub fn clear_origin(&self, origin: &str) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.origins.remove(origin);
        if let Some(ref root) = st.root_dir {
            let dir = root.join("caches").join(origin_dir_name(origin));
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn encode_origin_caches(caches: &BTreeMap<String, NamedCache>) -> Vec<u8> {
    let mut w = BinWriter::new();
    w.u32(caches.len() as u32);
    for (name, cache) in caches {
        w.str(name);
        w.u32(cache.entries.len() as u32);
        for e in &cache.entries {
            w.str(&e.request.url);
            w.str(&e.request.method);
            w.u32(e.request.headers.len() as u32);
            for (k, v) in &e.request.headers {
                w.str(k);
                w.str(v);
            }
            w.str(&e.response.url);
            w.u16(e.response.status);
            w.str(&e.response.status_text);
            w.u32(e.response.headers.len() as u32);
            for (k, v) in &e.response.headers {
                w.str(k);
                w.str(v);
            }
            w.bytes(&e.response.body);
        }
    }
    w.buf
}

fn decode_origin_caches(bytes: &[u8]) -> Result<BTreeMap<String, NamedCache>, StorageError> {
    let mut r = BinReader::new(bytes);
    let count = r.u32()? as usize;
    let mut out = BTreeMap::new();
    for _ in 0..count {
        let name = r.str()?;
        let entry_count = r.u32()? as usize;
        let mut entries = Vec::with_capacity(entry_count.min(256));
        for _ in 0..entry_count {
            let req_url = r.str()?;
            let req_method = r.str()?;
            let req_hdr_n = r.u32()? as usize;
            let mut req_headers = Vec::with_capacity(req_hdr_n.min(64));
            for _ in 0..req_hdr_n {
                req_headers.push((r.str()?, r.str()?));
            }
            let resp_url = r.str()?;
            let status = r.u16()?;
            let status_text = r.str()?;
            let resp_hdr_n = r.u32()? as usize;
            let mut resp_headers = Vec::with_capacity(resp_hdr_n.min(64));
            for _ in 0..resp_hdr_n {
                resp_headers.push((r.str()?, r.str()?));
            }
            let body = r.bytes()?.to_vec();
            entries.push(CacheEntry {
                request: CachedRequest { url: req_url, method: req_method, headers: req_headers },
                response: CachedResponse {
                    url: resp_url,
                    status,
                    status_text,
                    headers: resp_headers,
                    body,
                },
            });
        }
        out.insert(name, NamedCache { entries });
    }
    Ok(out)
}
