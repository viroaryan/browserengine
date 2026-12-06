//! RFC 6265 HTTP State Management Mechanism (Cookies).

use crate::sandbox::{SandboxCounters, site_key_of_host};
use nirvana_url::Url;

/// Cookie SameSite policy attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SameSite {
    Strict,
    #[default]
    Lax,
    None,
}

/// An HTTP cookie adhering to RFC 6265.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
    pub max_age: Option<i64>,
    pub host_only: bool,
}

impl Cookie {
    /// Determines whether this cookie matches the specified domain.
    /// Following RFC 6265 §5.1.3 & §5.3:
    /// - For host-only cookies (no explicit Domain attribute): exact host match only.
    /// - For domain cookies: identical string comparison, OR
    ///   `domain` is a suffix of `target_domain` preceded by '.'
    pub fn domain_matches(&self, target_domain: &str) -> bool {
        let cookie_domain = self.domain.to_ascii_lowercase();
        let target = target_domain.to_ascii_lowercase();

        if cookie_domain == target {
            return true;
        }

        if self.host_only {
            return false;
        }

        if target.ends_with(&cookie_domain) {
            let prefix_len = target.len() - cookie_domain.len();
            if prefix_len > 0 && target.as_bytes()[prefix_len - 1] == b'.' {
                return true;
            }
        }

        false
    }

    /// Determines whether this cookie matches the specified request path.
    /// Following RFC 6265 §5.1.4:
    /// - Identical path comparison, OR
    /// - `cookie.path` is a prefix of `target_path` and `cookie.path` ends with '/', OR
    /// - `cookie.path` is a prefix of `target_path` and the first character after prefix is '/'
    pub fn path_matches(&self, target_path: &str) -> bool {
        if self.path == target_path {
            return true;
        }

        if target_path.starts_with(&self.path) {
            if self.path.ends_with('/') {
                return true;
            }
            if target_path[self.path.len()..].starts_with('/') {
                return true;
            }
        }

        false
    }
}

/// Parses a `Set-Cookie` header value into a `Cookie`.
pub fn parse_set_cookie(header: &str, default_domain: &str, default_path: &str) -> Option<Cookie> {
    let mut parts = header.split(';');
    let name_value = parts.next()?.trim();
    let (name, value) = name_value.split_once('=')?;

    let name = name.trim().to_string();
    let value = value.trim().to_string();
    if name.is_empty() {
        return None;
    }

    let mut domain = default_domain.to_string();
    let mut host_only = true;
    let mut path = if default_path.is_empty() {
        "/".to_string()
    } else {
        default_path.to_string()
    };
    let mut secure = false;
    let mut http_only = false;
    let mut same_site = SameSite::Lax;
    let mut max_age = None;

    for part in parts {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "domain" => {
                    let d = val.trim_start_matches('.');
                    if !d.is_empty() {
                        domain = d.to_ascii_lowercase();
                        host_only = false;
                    }
                }
                "path" => {
                    if !val.is_empty() {
                        path = val.to_string();
                    }
                }
                "max-age" => {
                    if let Ok(secs) = val.parse::<i64>() {
                        max_age = Some(secs);
                    }
                }
                "samesite" => {
                    match val.to_ascii_lowercase().as_str() {
                        "strict" => same_site = SameSite::Strict,
                        "none" => same_site = SameSite::None,
                        _ => same_site = SameSite::Lax,
                    }
                }
                _ => {}
            }
        } else {
            let key = trimmed.to_ascii_lowercase();
            match key.as_str() {
                "secure" => secure = true,
                "httponly" => http_only = true,
                _ => {}
            }
        }
    }

    Some(Cookie {
        name,
        value,
        domain,
        path,
        secure,
        http_only,
        same_site,
        max_age,
        host_only,
    })
}

/// First-party cookie storage, partitioned by the top-level site of the tab.
///
/// A jar without a partition behaves like a flat cookie store (used by unit tests and
/// by embedders with no document context). Once [`CookieJar::set_top_level_site`] pins
/// the tab to a site, the jar is *strict first-party only*: a cookie can only be stored
/// for, and read by, host names that belong to that site. This keeps a document from
/// observing cookies planted by an unrelated third party in the same process.
#[derive(Debug, Clone, Default)]
pub struct CookieJar {
    cookies: Vec<Cookie>,
    partition: Option<String>,
    counters: SandboxCounters,
}

impl CookieJar {
    /// Creates a new empty, unpartitioned CookieJar.
    pub fn new() -> Self {
        Self {
            cookies: Vec::new(),
            partition: None,
            counters: SandboxCounters::default(),
        }
    }

    /// Attaches shared enforcement counters to this jar.
    pub fn set_counters(&mut self, counters: SandboxCounters) {
        self.counters = counters;
    }

    /// Pins the jar to the top-level site of the document being loaded.
    ///
    /// Passing `None` (or a URL without a host) disables partitioning.
    pub fn set_top_level_site(&mut self, url: Option<&Url>) {
        self.partition = url.and_then(crate::sandbox::site_key_of_url);
    }

    /// Returns the pinned top-level site, if any.
    pub fn top_level_site(&self) -> Option<&str> {
        self.partition.as_deref()
    }

    /// Returns whether `host` belongs to the pinned top-level site.
    fn in_partition(&self, host: &str) -> bool {
        match self.partition {
            Some(ref site) => site_key_of_host(host) == *site,
            None => true,
        }
    }

    /// Adds a cookie directly into the jar.
    /// Overwrites existing cookie with the same `(name, domain, path)`.
    /// Evicts matching cookie if `max_age <= 0`.
    pub fn add_cookie(&mut self, cookie: Cookie) {
        if let Some(max_age) = cookie.max_age
            && max_age <= 0
        {
            self.cookies.retain(|c| {
                !(c.name.eq_ignore_ascii_case(&cookie.name)
                    && c.domain.eq_ignore_ascii_case(&cookie.domain)
                    && c.path == cookie.path)
            });
            return;
        }

        if let Some(existing) = self.cookies.iter_mut().find(|c| {
            c.name.eq_ignore_ascii_case(&cookie.name)
                && c.domain.eq_ignore_ascii_case(&cookie.domain)
                && c.path == cookie.path
        }) {
            *existing = cookie;
        } else {
            self.cookies.push(cookie);
        }
    }

    /// Stores a parsed cookie in the jar under default HTTP context.
    pub fn store(&mut self, cookie: Cookie, origin: &Url) {
        self.store_with_context(cookie, origin, true);
    }

    /// Stores a parsed cookie in the jar with access context validation.
    /// Follows RFC 6265 §5.3:
    /// - Step 5: Ignores cookies whose domain is not a suffix of the request host.
    /// - Step 11: Non-HTTP APIs (e.g. JavaScript document.cookie) cannot overwrite HttpOnly cookies.
    /// - Step 3: Evicts cookie if Max-Age <= 0.
    pub fn store_with_context(&mut self, cookie: Cookie, origin: &Url, is_http: bool) {
        let Some(origin_host) = origin.host() else {
            return;
        };

        if !self.in_partition(origin_host) {
            self.counters.add_third_party_cookies_rejected(1);
            return;
        }

        let cookie_domain = cookie.domain.to_ascii_lowercase();
        let origin_host_lower = origin_host.to_ascii_lowercase();

        let origin_matches = if origin_host_lower == cookie_domain {
            true
        } else if origin_host_lower.ends_with(&cookie_domain) {
            let prefix_len = origin_host_lower.len() - cookie_domain.len();
            prefix_len > 0 && origin_host_lower.as_bytes()[prefix_len - 1] == b'.'
        } else {
            false
        };

        if !origin_matches {
            return;
        }

        // RFC 6265 §5.2.2: Evict matching cookie on Max-Age <= 0
        if let Some(max_age) = cookie.max_age
            && max_age <= 0
        {
            self.cookies.retain(|c| {
                !(c.name.eq_ignore_ascii_case(&cookie.name)
                    && c.domain.eq_ignore_ascii_case(&cookie.domain)
                    && c.path == cookie.path)
            });
            return;
        }

        if let Some(existing) = self.cookies.iter_mut().find(|c| {
            c.name.eq_ignore_ascii_case(&cookie.name)
                && c.domain.eq_ignore_ascii_case(&cookie.domain)
                && c.path == cookie.path
        }) {
            // RFC 6265 §5.3 Step 11: Non-HTTP APIs cannot overwrite HttpOnly cookies
            if !is_http && existing.http_only {
                return;
            }
            *existing = cookie;
        } else {
            self.cookies.push(cookie);
        }
    }

    /// Returns references to all cookies that match the target URL and access context.
    /// - If `is_http` is false (e.g. JavaScript `document.cookie`), `http_only` cookies are omitted.
    /// - If URL scheme is not `https`, `secure` cookies are omitted.
    /// - When the jar is partitioned, cookies of other sites are omitted.
    pub fn get_cookies_for_url(&self, url: &Url, is_http: bool) -> Vec<&Cookie> {
        self.get_cookies_for_request(url, is_http, false)
    }

    /// Returns matching cookies, additionally enforcing `SameSite` for cross-site requests.
    ///
    /// `cross_site` marks a request whose site differs from the top-level document site
    /// (e.g. a third-party subresource); `SameSite=Lax`/`Strict` cookies are withheld
    /// there, and `SameSite=None` requires `Secure` on an insecure connection.
    pub fn get_cookies_for_request(
        &self,
        url: &Url,
        is_http: bool,
        cross_site: bool,
    ) -> Vec<&Cookie> {
        let Some(target_domain) = url.host() else {
            return Vec::new();
        };
        let target_path = url.path();
        let is_secure_conn = url.scheme().eq_ignore_ascii_case("https");

        self.cookies
            .iter()
            .filter(|c| {
                if !is_http && c.http_only {
                    return false;
                }
                if c.secure && !is_secure_conn {
                    return false;
                }
                if !self.in_partition(&c.domain) {
                    return false;
                }
                if cross_site {
                    if matches!(c.same_site, SameSite::Lax | SameSite::Strict) {
                        return false;
                    }
                    if c.same_site == SameSite::None && !c.secure {
                        return false;
                    }
                }
                if !c.domain_matches(target_domain) {
                    return false;
                }
                if !c.path_matches(target_path) {
                    return false;
                }
                true
            })
            .collect()
    }

    /// Generates the standard `Cookie: ...` header value string for network requests.
    pub fn get_cookie_header_value(&self, url: &Url, is_http: bool) -> Option<String> {
        self.get_cookie_header_value_for_request(url, is_http, false)
    }

    /// Generates the `Cookie:` header value with an explicit same-site/cross-site context.
    pub fn get_cookie_header_value_for_request(
        &self,
        url: &Url,
        is_http: bool,
        cross_site: bool,
    ) -> Option<String> {
        let matching = self.get_cookies_for_request(url, is_http, cross_site);
        if matching.is_empty() {
            return None;
        }

        let cookie_str = matching
            .into_iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ");

        Some(cookie_str)
    }

    /// Returns all cookies currently in the jar.
    pub fn all_cookies(&self) -> &[Cookie] {
        &self.cookies
    }

    /// Returns references to all cookies that match the target URL string and access context.
    pub fn get_cookies_for_url_str(&self, url_str: &str, is_http: bool) -> Vec<&Cookie> {
        match Url::parse(url_str) {
            Ok(url) => self.get_cookies_for_url(&url, is_http),
            Err(_) => Vec::new(),
        }
    }

    /// Clears all cookies from the jar.
    pub fn clear(&mut self) {
        self.cookies.clear();
    }
}
