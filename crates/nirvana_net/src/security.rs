//! Web Security primitives: Origin, Same-Origin Policy (SOP), Mixed Content detection, and CSP.

use nirvana_url::Url;
use std::collections::HashMap;

/// An origin per the WHATWG HTML standard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Tuple {
        scheme: String,
        host: String,
        port: u16,
    },
    Opaque(u64),
}

static OPAQUE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl Origin {
    /// Constructs an `Origin` from a parsed `Url`.
    pub fn from_url(url: &Url) -> Self {
        let scheme = url.scheme().to_ascii_lowercase();
        if scheme == "data" || scheme == "javascript" || scheme == "about" {
            let id = OPAQUE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Origin::Opaque(id);
        }

        let Some(host) = url.host() else {
            let id = OPAQUE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Origin::Opaque(id);
        };

        let port = url.port();

        Origin::Tuple {
            scheme,
            host: host.to_ascii_lowercase(),
            port,
        }
    }

    /// Returns whether this origin is opaque.
    pub fn is_opaque(&self) -> bool {
        matches!(self, Origin::Opaque(_))
    }

    /// Returns the scheme of the origin, if not opaque.
    pub fn scheme(&self) -> &str {
        match self {
            Origin::Tuple { scheme, .. } => scheme,
            Origin::Opaque(_) => "opaque",
        }
    }

    /// Returns the host of the origin, if not opaque.
    pub fn host(&self) -> Option<&str> {
        match self {
            Origin::Tuple { host, .. } => Some(host),
            Origin::Opaque(_) => None,
        }
    }

    /// Returns the port of the origin, if not opaque.
    pub fn port(&self) -> Option<u16> {
        match self {
            Origin::Tuple { port, .. } => Some(*port),
            Origin::Opaque(_) => None,
        }
    }

    /// Determines whether two origins are identical according to Same-Origin Policy.
    pub fn is_same_origin(&self, other: &Origin) -> bool {
        match (self, other) {
            (
                Origin::Tuple {
                    scheme: s1,
                    host: h1,
                    port: p1,
                },
                Origin::Tuple {
                    scheme: s2,
                    host: h2,
                    port: p2,
                },
            ) => s1 == s2 && h1 == h2 && p1 == p2,
            _ => false, // Opaque origins never match
        }
    }

    /// Returns the key under which origin-scoped state (Web Storage) is partitioned.
    ///
    /// Opaque origins all map to the single `"null"` key: they can never be same-origin
    /// with each other, and a stable key keeps `data:`/`about:blank` documents from
    /// silently losing the storage written moments earlier in the same document.
    pub fn storage_key(&self) -> String {
        match self {
            Origin::Tuple { .. } => self.as_string(),
            Origin::Opaque(_) => "null".to_string(),
        }
    }

    /// Serializes the origin as a string (e.g. `https://example.com` or `https://example.com:8443`).
    pub fn as_string(&self) -> String {
        match self {
            Origin::Tuple { scheme, host, port } => {
                let is_default_port = matches!((scheme.as_str(), *port), ("http", 80) | ("https", 443));
                if is_default_port || *port == 0 {
                    format!("{scheme}://{host}")
                } else {
                    format!("{scheme}://{host}:{port}")
                }
            }
            Origin::Opaque(id) => format!("null:{id}"),
        }
    }
}

/// Detects whether a subresource request constitutes mixed content.
/// If document origin is HTTPS and subresource is HTTP, returns `true`.
pub fn is_mixed_content(doc_origin: &Origin, subresource_url: &Url) -> bool {
    if !doc_origin.scheme().eq_ignore_ascii_case("https") {
        return false;
    }
    let sub_scheme = subresource_url.scheme().to_ascii_lowercase();
    sub_scheme == "http" || sub_scheme == "ws"
}

/// Content-Security-Policy (CSP) Directives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CspDirective {
    DefaultSrc,
    ScriptSrc,
    StyleSrc,
    ImgSrc,
    FontSrc,
    ConnectSrc,
}

/// A parsed Content-Security-Policy header.
#[derive(Debug, Clone, Default)]
pub struct CspPolicy {
    directives: HashMap<CspDirective, Vec<String>>,
}

impl CspPolicy {
    /// Parses a `Content-Security-Policy` header value.
    pub fn parse(header: &str) -> Option<Self> {
        let mut directives = HashMap::new();
        for directive_str in header.split(';') {
            let mut tokens = directive_str.split_whitespace();
            let Some(name) = tokens.next() else {
                continue;
            };
            let dir = match name.to_ascii_lowercase().as_str() {
                "default-src" => CspDirective::DefaultSrc,
                "script-src" => CspDirective::ScriptSrc,
                "style-src" => CspDirective::StyleSrc,
                "img-src" => CspDirective::ImgSrc,
                "font-src" => CspDirective::FontSrc,
                "connect-src" => CspDirective::ConnectSrc,
                _ => continue,
            };
            let sources: Vec<String> = tokens.map(|s| s.to_string()).collect();
            directives.insert(dir, sources);
        }
        Some(Self { directives })
    }

    /// Evaluates whether a resource URL is permitted by the policy for given directive and document origin.
    pub fn is_allowed(&self, directive: CspDirective, url: &Url, doc_origin: &Origin) -> bool {
        self.is_allowed_with_nonce(directive, url, doc_origin, None, false)
    }

    /// Evaluates whether a `<script>` request is permitted by CSP Level 3 `script-src`,
    /// honoring matching `'nonce-<value>'` attributes and `'strict-dynamic'` trust propagation.
    pub fn allows_script_request(
        &self,
        url: &Url,
        doc_origin: &Origin,
        nonce: Option<&str>,
        is_dynamic: bool,
    ) -> bool {
        self.is_allowed_with_nonce(CspDirective::ScriptSrc, url, doc_origin, nonce, is_dynamic)
    }

    fn is_allowed_with_nonce(
        &self,
        directive: CspDirective,
        url: &Url,
        doc_origin: &Origin,
        nonce: Option<&str>,
        is_dynamic: bool,
    ) -> bool {
        let sources = self
            .directives
            .get(&directive)
            .or_else(|| self.directives.get(&CspDirective::DefaultSrc));

        let Some(sources) = sources else {
            return true; // No policy restriction for this directive
        };

        // Per CSP Level 3 §4.2 / §6.7.2: `'strict-dynamic'` trusts scripts added
        // dynamically by an already-trusted script, and any parser-inserted script
        // carrying a matching nonce is trusted regardless of host allow-lists.
        if directive == CspDirective::ScriptSrc {
            let has_strict_dynamic = sources
                .iter()
                .any(|s| s.trim().eq_ignore_ascii_case("'strict-dynamic'"));
            if has_strict_dynamic && is_dynamic {
                return true;
            }
            if let Some(actual) = nonce {
                let nonce_ok = sources.iter().any(|s| {
                    s.trim()
                        .strip_prefix("'nonce-")
                        .and_then(|rest| rest.strip_suffix('\''))
                        .is_some_and(|expected| actual == expected)
                });
                if nonce_ok {
                    return true;
                }
            }
            // Note: with `'strict-dynamic'`, host/scheme/'self' expressions are ignored for
            // non-nonce static external scripts in strict CSP Level 3, unless no strict-dynamic.
        }

        let sub_scheme = url.scheme();
        let sub_host = url.host().unwrap_or("");

        for source in sources {
            let src = source.trim();
            if src == "*" {
                return true;
            }
            if src.eq_ignore_ascii_case("'self'") {
                let sub_origin = Origin::from_url(url);
                if doc_origin.is_same_origin(&sub_origin) {
                    return true;
                }
            }
            if let Some(expected_scheme) = src.strip_suffix(':')
                && sub_scheme.eq_ignore_ascii_case(expected_scheme)
            {
                return true;
            }
            if let Ok(allowed_url) = Url::parse(src)
                && let Some(allowed_host) = allowed_url.host()
                && sub_host.eq_ignore_ascii_case(allowed_host)
                && sub_scheme.eq_ignore_ascii_case(allowed_url.scheme())
            {
                return true;
            }
            // Handle CSP host-sources without scheme (e.g. "thumb.wikimedia.org") and wildcard
            // subdomains (e.g. "*.wikimedia.org" or "https://*.wikimedia.org").
            let (req_scheme, host_part) = if let Some((sch, rest)) = src.split_once("://") {
                (Some(sch), rest)
            } else {
                (None, src)
            };
            let scheme_ok = match req_scheme {
                Some(sch) => sub_scheme.eq_ignore_ascii_case(sch),
                None => sub_scheme.eq_ignore_ascii_case("https") || sub_scheme.eq_ignore_ascii_case("http"),
            };
            if scheme_ok && !host_part.is_empty() && !host_part.starts_with('\'') {
                let host_no_path = host_part.split('/').next().unwrap_or(host_part);
                let host_only = host_no_path.split(':').next().unwrap_or(host_no_path);
                if let Some(suffix) = host_only.strip_prefix("*.") {
                    let sub_low = sub_host.to_ascii_lowercase();
                    let suf_low = suffix.to_ascii_lowercase();
                    if sub_low == suf_low || sub_low.ends_with(&format!(".{suf_low}")) {
                        return true;
                    }
                } else if sub_host.eq_ignore_ascii_case(host_only) {
                    return true;
                }
            }
        }

        false
    }

    /// Returns whether a directive (or a `default-src` fallback) is present.
    pub fn has_directive(&self, directive: CspDirective) -> bool {
        self.directives.contains_key(&directive)
            || self.directives.contains_key(&CspDirective::DefaultSrc)
    }

    /// Returns whether an inline block is permitted for `directive`.
    ///
    /// Inline code is allowed only when the governing source list contains
    /// `'unsafe-inline'` (or `*`), or when the element carries a nonce listed as
    /// `'nonce-<value>'`. Hashes are not evaluated (we do not hash block bodies).
    pub fn allows_inline(&self, directive: CspDirective, nonce: Option<&str>) -> bool {
        let sources = self
            .directives
            .get(&directive)
            .or_else(|| self.directives.get(&CspDirective::DefaultSrc));

        let Some(sources) = sources else {
            return true;
        };

        for source in sources {
            let src = source.trim();
            if src == "*" || src == "'unsafe-inline'" || src == "'strict-dynamic'" {
                return true;
            }
            if let Some(expected) = src.strip_prefix("'nonce-").and_then(|s| s.strip_suffix('\''))
                && let Some(actual) = nonce
                && actual == expected
            {
                return true;
            }
        }

        false
    }
}
