//! ResourceLoader orchestrating protocol handlers and in-memory cache.

use crate::cache::ResourceCache;
use crate::error::NetError;
use crate::handler::{DataUriHandler, FileHandler, ProtocolHandler};
use crate::http::HttpHandler;
use crate::response::Response;
use nirvana_url::Url;
use std::sync::Arc;

/// Central coordinator for loading web resources across all supported protocols.
#[derive(Debug, Clone)]
pub struct ResourceLoader {
    handlers: Arc<Vec<Box<dyn ProtocolHandler>>>,
    cache: Arc<ResourceCache>,
}

impl Default for ResourceLoader {
    fn default() -> Self {
        Self::new()
    }
}

impl ResourceLoader {
    /// Creates a new ResourceLoader pre-configured with HTTP, File, and Data URI handlers.
    pub fn new() -> Self {
        let handlers: Vec<Box<dyn ProtocolHandler>> = vec![
            Box::new(HttpHandler::default()),
            Box::new(FileHandler),
            Box::new(DataUriHandler),
        ];

        Self {
            handlers: Arc::new(handlers),
            cache: Arc::new(ResourceCache::default()),
        }
    }

    /// Creates a ResourceLoader with custom protocol handlers.
    pub fn with_handlers(handlers: Vec<Box<dyn ProtocolHandler>>) -> Self {
        Self {
            handlers: Arc::new(handlers),
            cache: Arc::new(ResourceCache::default()),
        }
    }

    /// Access the internal resource cache.
    pub fn cache(&self) -> &Arc<ResourceCache> {
        &self.cache
    }

    /// Fetches a resource from the given parsed `Url`.
    /// Checks in-memory cache first, then dispatches to the matching protocol handler.
    pub fn fetch(&self, url: &Url) -> Result<Response, NetError> {
        self.fetch_with_headers(url, &[])
    }

    /// Fetches a resource with custom request headers (e.g. `Cookie: ...`).
    pub fn fetch_with_headers(&self, url: &Url, headers: &[(&str, &str)]) -> Result<Response, NetError> {
        self.fetch_internal(url, headers, false, None)
    }

    /// A navigation fetch whose redirect targets pass through `rewrite` before they are
    /// followed (tracking-parameter stripping). Cached like [`Self::fetch_with_headers`].
    pub fn fetch_navigation_rewriting(
        &self,
        url: &Url,
        headers: &[(&str, &str)],
        rewrite: &crate::client::RedirectRewrite,
    ) -> Result<Response, NetError> {
        self.fetch_internal(url, headers, false, Some(rewrite))
    }

    /// Sends a navigation with a request body (a POSTed form). Never answered from or stored
    /// in the cache, and it drops any cached copy of `url`.
    pub fn post_with_headers(
        &self,
        url: &Url,
        headers: &[(&str, &str)],
        content_type: &str,
        body: &[u8],
    ) -> Result<Response, NetError> {
        let handler = self
            .handlers
            .iter()
            .find(|h| h.can_handle(url.scheme()))
            .ok_or_else(|| NetError::UnsupportedScheme(url.scheme().to_string()))?;
        self.cache.remove(&url.as_str());
        handler.send_navigation_with_body(url, headers, content_type, body)
    }

    /// Fetches a subresource with tighter deadline budgets so slow trackers/CDNs cannot stall page load.
    pub fn fetch_fast_with_headers(&self, url: &Url, headers: &[(&str, &str)]) -> Result<Response, NetError> {
        self.fetch_internal(url, headers, true, None)
    }

    fn fetch_internal(
        &self,
        url: &Url,
        headers: &[(&str, &str)],
        fast: bool,
        rewrite: Option<&crate::client::RedirectRewrite>,
    ) -> Result<Response, NetError> {
        let url_str = url.as_str();
        let has_auth = headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
        let has_cookie = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie"));

        // 1. Check cache. `data:` bodies are already in hand, so they are never cached.
        let cacheable_scheme = url.scheme() != "data";
        let mut validators: Vec<(&str, String)> = Vec::new();
        if !has_auth && cacheable_scheme {
            match self.cache.lookup(&url_str) {
                crate::cache::Lookup::Fresh(cached) => {
                    if !has_cookie || crate::cache::is_public_cacheable(&cached) {
                        return Ok(cached);
                    }
                }
                crate::cache::Lookup::Stale {
                    if_none_match,
                    if_modified_since,
                } => {
                    let caller_validates = headers.iter().any(|(k, _)| {
                        k.eq_ignore_ascii_case("if-none-match") || k.eq_ignore_ascii_case("if-modified-since")
                    });
                    if !caller_validates {
                        if let Some(etag) = if_none_match {
                            validators.push(("If-None-Match", etag));
                        }
                        if let Some(lm) = if_modified_since {
                            validators.push(("If-Modified-Since", lm));
                        }
                    }
                }
                crate::cache::Lookup::Miss => {}
            }
        }

        // 2. Find matching handler
        let handler = self
            .handlers
            .iter()
            .find(|h| h.can_handle(url.scheme()))
            .ok_or_else(|| NetError::UnsupportedScheme(url.scheme().to_string()))?;

        // 3. Fetch resource, revalidating a stale copy when we have one.
        let send = |extra: &[(&str, String)]| -> Result<Response, NetError> {
            let mut all: Vec<(&str, &str)> = headers.to_vec();
            all.extend(extra.iter().map(|(k, v)| (*k, v.as_str())));
            if fast {
                handler.fetch_fast_with_headers(url, &all)
            } else if let Some(rw) = rewrite {
                handler.fetch_navigation_rewriting(url, &all, rw)
            } else {
                handler.fetch_with_headers(url, &all)
            }
        };
        let mut response = send(&validators)?;
        if response.status == 304 && !validators.is_empty() {
            if let Some(cached) = self.cache.revalidated(&url_str, &response) {
                return Ok(cached);
            }
            // The stored copy vanished meanwhile: ask again without validators.
            response = send(&[])?;
        }

        // 4. Store in cache when the request is cacheable; the cache applies the
        // status and Cache-Control rules.
        if cacheable_scheme && !has_auth && (!has_cookie || crate::cache::is_public_cacheable(&response)) {
            self.cache.insert(url_str, response.clone());
        } else if cacheable_scheme {
            self.cache.remove(&url_str);
        }

        Ok(response)
    }

    /// Helper to parse a URL string and fetch the resource.
    pub fn fetch_string(&self, url_str: &str) -> Result<Response, NetError> {
        let url = Url::parse(url_str)?;
        self.fetch(&url)
    }

    /// Clears the internal resource cache.
    pub fn clear_cache(&self) {
        self.cache.clear();
    }
}
