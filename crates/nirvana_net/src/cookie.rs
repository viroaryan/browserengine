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
    /// When the cookie expires, in Unix seconds. `None` is a session cookie that lives
    /// until the browser closes. Set from `Max-Age` (which wins) or `Expires`.
    pub expires: Option<i64>,
}

/// Current time in Unix seconds.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// The default cookie path for a request path (RFC 6265 §5.1.4): the directory part,
/// so a cookie set by `/account/login` applies to all of `/account`.
pub fn default_cookie_path(request_path: &str) -> &str {
    if !request_path.starts_with('/') {
        return "/";
    }
    match request_path.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &request_path[..i],
    }
}

/// Parses a cookie date (`Expires=`) with the lenient algorithm of RFC 6265 §5.1.1, which
/// accepts every date format servers actually send. Returns Unix seconds.
pub fn parse_cookie_date(input: &str) -> Option<i64> {
    let is_delim = |c: char| {
        c == '\t' || (' '..='/').contains(&c) || (';'..='@').contains(&c) || ('['..='`').contains(&c)
            || ('{'..='~').contains(&c)
    };
    let (mut time, mut day, mut month, mut year) = (None, None, None, None);
    for token in input.split(is_delim).filter(|t| !t.is_empty()) {
        if time.is_none() {
            let parts: Vec<&str> = token.split(':').collect();
            if parts.len() == 3 {
                let digits = |p: &str| {
                    let d: String = p.chars().take_while(char::is_ascii_digit).collect();
                    (!d.is_empty() && d.len() <= 2).then(|| d.parse::<u32>().ok()).flatten()
                };
                if let (Some(h), Some(m), Some(sec)) = (digits(parts[0]), digits(parts[1]), digits(parts[2])) {
                    time = Some((h, m, sec));
                    continue;
                }
            }
        }
        let lead: String = token.chars().take_while(char::is_ascii_digit).collect();
        if day.is_none() && (1..=2).contains(&lead.len()) && token.len() == lead.len() {
            day = lead.parse::<u32>().ok();
            continue;
        }
        if month.is_none() && token.len() >= 3 {
            const MONTHS: [&str; 12] =
                ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
            // `get`: a server can send any UTF-8 here, and byte 3 may be mid-character.
            let head = token.get(..3).map(str::to_ascii_lowercase).unwrap_or_default();
            if let Some(i) = MONTHS.iter().position(|m| *m == head) {
                month = Some(i as u32 + 1);
                continue;
            }
        }
        if year.is_none() && (2..=4).contains(&lead.len()) {
            year = lead.parse::<i64>().ok();
            continue;
        }
    }
    let (h, mi, sec) = time?;
    let (day, month, mut year) = (day?, month?, year?);
    if (70..=99).contains(&year) {
        year += 1900;
    } else if (0..=69).contains(&year) {
        year += 2000;
    }
    if !(1..=31).contains(&day) || year < 1601 || h > 23 || mi > 59 || sec > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + i64::from(h) * 3600 + i64::from(mi) * 60 + i64::from(sec))
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Most cookies kept for one domain; the oldest are dropped past this (browsers use ~180).
const MAX_COOKIES_PER_DOMAIN: usize = 180;
/// Most cookies kept in one jar.
const MAX_COOKIES_TOTAL: usize = 4000;
/// Largest `name=value` accepted, in bytes (RFC 6265 §6.1 minimum is 4096).
const MAX_COOKIE_BYTES: usize = 4096;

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
/// Whether `domain` is a public suffix (the ICANN and private sections of the list in
/// [`crate::chrome_net_zstd::PublicSuffixTable`], plus the implicit `*` rule for an unknown TLD).
fn is_public_suffix(domain: &str) -> bool {
    static TABLE: std::sync::OnceLock<crate::chrome_net_zstd::PublicSuffixTable> = std::sync::OnceLock::new();
    let d = domain.trim_end_matches('.');
    if d.is_empty() || d.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    let labels = d.split('.').count();
    TABLE.get_or_init(Default::default).public_suffix_label_count(d) >= labels
}

pub fn parse_set_cookie(header: &str, default_domain: &str, default_path: &str) -> Option<Cookie> {
    parse_set_cookie_at(header, default_domain, default_path, unix_now())
}

/// [`parse_set_cookie`] with an explicit clock, for `Max-Age` and tests.
pub fn parse_set_cookie_at(
    header: &str,
    default_domain: &str,
    default_path: &str,
    now: i64,
) -> Option<Cookie> {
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
    let mut expires_attr: Option<i64> = None;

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
                    // RFC 6265 §5.2.2: an optional '-' then digits; anything else is ignored.
                    let body = val.strip_prefix('-').unwrap_or(val);
                    if !body.is_empty() && body.bytes().all(|b| b.is_ascii_digit()) {
                        max_age = Some(val.parse::<i64>().unwrap_or(if val.starts_with('-') {
                            i64::MIN / 4
                        } else {
                            i64::MAX / 4
                        }));
                    }
                }
                "expires" => {
                    if let Some(t) = parse_cookie_date(val) {
                        expires_attr = Some(t);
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

    let expires = match max_age {
        Some(secs) if secs <= 0 => Some(i64::MIN / 4),
        Some(secs) => Some(now.saturating_add(secs)),
        None => expires_attr,
    };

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
        expires,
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
    /// Bumped on every change, so a caller can tell whether the jar needs saving.
    version: u64,
}

impl CookieJar {
    /// Creates a new empty, unpartitioned CookieJar.
    pub fn new() -> Self {
        Self {
            cookies: Vec::new(),
            partition: None,
            counters: SandboxCounters::default(),
            version: 0,
        }
    }

    /// Changes whenever a cookie is added, replaced or removed.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Inserts, replaces or (for an expired cookie) deletes `cookie`, enforcing size limits.
    /// `replace_ok` decides whether an existing cookie with the same key may be replaced.
    fn put(&mut self, cookie: Cookie, now: i64, replace_ok: impl Fn(&Cookie) -> bool) {
        let same_key = |c: &Cookie| {
            c.name == cookie.name && c.domain.eq_ignore_ascii_case(&cookie.domain) && c.path == cookie.path
        };
        if cookie.expires.is_some_and(|t| t <= now) {
            let before = self.cookies.len();
            self.cookies.retain(|c| !(same_key(c) && replace_ok(c)));
            if self.cookies.len() != before {
                self.version += 1;
            }
            return;
        }
        if cookie.name.len() + cookie.value.len() > MAX_COOKIE_BYTES {
            return;
        }
        if let Some(i) = self.cookies.iter().position(same_key) {
            if !replace_ok(&self.cookies[i]) {
                return;
            }
            // Re-inserted at the end: the list stays ordered oldest first.
            self.cookies.remove(i);
        }
        let domain = cookie.domain.to_ascii_lowercase();
        self.cookies.push(cookie);
        self.version += 1;
        self.cookies.retain(|c| c.expires.is_none_or(|t| t > now));
        let per_domain = self.cookies.iter().filter(|c| c.domain.eq_ignore_ascii_case(&domain)).count();
        if per_domain > MAX_COOKIES_PER_DOMAIN
            && let Some(i) = self.cookies.iter().position(|c| c.domain.eq_ignore_ascii_case(&domain)) {
                self.cookies.remove(i);
            }
        if self.cookies.len() > MAX_COOKIES_TOTAL {
            let excess = self.cookies.len() - MAX_COOKIES_TOTAL;
            self.cookies.drain(..excess);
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
    pub fn add_cookie(&mut self, mut cookie: Cookie) {
        if cookie.expires.is_none()
            && let Some(secs) = cookie.max_age
        {
            cookie.expires = Some(if secs <= 0 { i64::MIN / 4 } else { unix_now().saturating_add(secs) });
        }
        self.put(cookie, unix_now(), |_| true);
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
    pub fn store_with_context(&mut self, mut cookie: Cookie, origin: &Url, is_http: bool) {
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

        // RFC 6265 §5.3 step 5: a `Domain` that is a public suffix (`com`, `co.uk`,
        // `github.io`) would send the cookie to every site under it. Keep it host-only when
        // it is the request's own host, otherwise drop it.
        if !cookie.host_only && is_public_suffix(&cookie_domain) {
            if cookie_domain != origin_host_lower {
                return;
            }
            cookie.host_only = true;
        }

        let secure_origin = origin.scheme().eq_ignore_ascii_case("https")
            || matches!(origin_host_lower.as_str(), "localhost" | "127.0.0.1" | "[::1]");
        // RFC 6265bis §5.6: only a secure page may set a `Secure` cookie.
        if cookie.secure && !secure_origin {
            return;
        }
        // Cookie name prefixes (RFC 6265bis §4.1.3).
        if cookie.name.starts_with("__Secure-") && !(cookie.secure && secure_origin) {
            return;
        }
        if cookie.name.starts_with("__Host-")
            && !(cookie.secure && secure_origin && cookie.host_only && cookie.path == "/")
        {
            return;
        }
        // `SameSite=None` without `Secure` is rejected by current browsers.
        if cookie.same_site == SameSite::None && !cookie.secure {
            return;
        }

        self.put(cookie, unix_now(), |existing| is_http || !existing.http_only);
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

        let now = unix_now();
        let mut out: Vec<&Cookie> = self
            .cookies
            .iter()
            .filter(|c| {
                if c.expires.is_some_and(|t| t <= now) {
                    return false;
                }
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
            .collect();
        // RFC 6265 §5.4: longer paths first; equal paths keep creation order (stable sort).
        out.sort_by_key(|b| std::cmp::Reverse(b.path.len()));
        out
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
        if !self.cookies.is_empty() {
            self.cookies.clear();
            self.version += 1;
        }
    }

    /// Removes every cookie whose domain belongs to `host`'s site (for "clear site data").
    pub fn clear_site(&mut self, host: &str) {
        let site = site_key_of_host(host);
        let before = self.cookies.len();
        self.cookies.retain(|c| site_key_of_host(&c.domain) != site);
        if self.cookies.len() != before {
            self.version += 1;
        }
    }

    /// Serialises the cookies that outlive the browser session (those with an expiry still
    /// in the future). Session cookies are left out, as in every browser.
    pub fn to_persistent_string(&self, now: i64) -> String {
        let mut out = String::from("NIRVANA-COOKIES 1\n");
        for c in &self.cookies {
            let Some(exp) = c.expires else { continue };
            if exp <= now {
                continue;
            }
            let flags = format!(
                "{}{}{}",
                if c.secure { 's' } else { '-' },
                if c.http_only { 'h' } else { '-' },
                if c.host_only { 'o' } else { '-' },
            );
            let ss = match c.same_site {
                SameSite::Strict => "strict",
                SameSite::Lax => "lax",
                SameSite::None => "none",
            };
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                escape_field(&c.name),
                escape_field(&c.value),
                escape_field(&c.domain),
                escape_field(&c.path),
                flags,
                ss,
                exp
            ));
        }
        out
    }

    /// Loads cookies written by [`Self::to_persistent_string`], skipping expired or malformed
    /// lines. A loaded cookie replaces one with the same name, domain and path. Returns how
    /// many cookies were loaded.
    pub fn load_persistent_str(&mut self, data: &str, now: i64) -> usize {
        let mut lines = data.lines();
        if lines.next() != Some("NIRVANA-COOKIES 1") {
            return 0;
        }
        let mut loaded = 0;
        for line in lines {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() != 7 {
                continue;
            }
            let (Some(name), Some(value), Some(domain), Some(path)) =
                (unescape_field(f[0]), unescape_field(f[1]), unescape_field(f[2]), unescape_field(f[3]))
            else {
                continue;
            };
            let Ok(exp) = f[6].parse::<i64>() else { continue };
            if exp <= now || name.is_empty() || domain.is_empty() || !path.starts_with('/') {
                continue;
            }
            let flags = f[4].as_bytes();
            if flags.len() != 3 {
                continue;
            }
            let same_site = match f[5] {
                "strict" => SameSite::Strict,
                "none" => SameSite::None,
                _ => SameSite::Lax,
            };
            self.put(
                Cookie {
                    name,
                    value,
                    domain,
                    path,
                    secure: flags[0] == b's',
                    http_only: flags[1] == b'h',
                    host_only: flags[2] == b'o',
                    same_site,
                    max_age: None,
                    expires: Some(exp),
                },
                now,
                |_| true,
            );
            loaded += 1;
        }
        loaded
    }
}

/// Escapes `%`, tab, CR and LF so a field fits on one tab-separated line.
fn escape_field(s: &str) -> String {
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

fn unescape_field(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut it = s.char_indices();
    while let Some((i, c)) = it.next() {
        if c == '%' {
            let hex = s.get(i + 1..i + 3)?;
            let byte = u8::from_str_radix(hex, 16).ok()?;
            out.push(char::from(byte));
            it.next();
            it.next();
        } else {
            out.push(c);
        }
    }
    Some(out)
}
