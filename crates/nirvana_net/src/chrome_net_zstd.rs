#![forbid(unsafe_code)]

//! Chrome-aligned HTTP request headers, Fetch Metadata, User-Agent Client Hints,
//! mixed-content auto-upgrade policy, HSTS preload/dynamic enforcement, strict TLS
//! security auditing, RFC 6962 Certificate Transparency (CT) SCT verification,
//! and a pure-Rust RFC 8878 Zstandard (`zstd`) decompressor and frame builder.
//!
//! Coverage:
//! - `G-01..G-04`: [`ChromeHeaderBuilder`], [`ClientHintsProfile`], [`FetchMetadata`],
//!   [`FetchDestination`], [`FetchMode`], [`FetchSite`], eTLD+1 Public Suffix
//!   classification, RFC 8941 structured headers, W3C Referrer Policy, and Chrome
//!   canonical header ordering.
//! - `G-05..G-08`: [`MixedContentPolicy`], [`MixedContentDecision`], [`HstsStore`],
//!   [`TlsSecurityAudit`], [`CtSctVerifier`], [`SctRecord`], RFC 6962 binary SCT
//!   parsing, SHA-256 Merkle audit proofs, and Chrome CT operator-diversity policy.
//! - `G-09..G-11`: [`ZstdDecoder`], [`ZstdFrameHeader`], [`FseTable`],
//!   [`ZstdHuffmanTable`], [`xxhash64`], [`decode_zstd`], [`ZstdFrameBuilder`], and
//!   [`compress_zstd`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

// ============================================================================
// SECTION 1: ORIGIN PARSING, PUBLIC SUFFIX LIST (eTLD+1), AND SITE KEYS (G-01)
// ============================================================================

/// Error returned when parsing an origin, URL, or header value fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderPolicyError {
    /// Input URL or origin string was empty or malformed.
    InvalidOrigin(String),
    /// Scheme is missing or contains invalid characters.
    InvalidScheme(String),
    /// Host is empty or contains invalid characters.
    InvalidHost(String),
    /// Port number could not be parsed as `u16`.
    InvalidPort(String),
    /// Header name or value contained forbidden control characters (CRLF/NUL).
    HeaderInjection(String),
    /// Structured field syntax error (RFC 8941).
    StructuredFieldError(String),
}

impl fmt::Display for HeaderPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOrigin(msg) => write!(f, "invalid origin: {msg}"),
            Self::InvalidScheme(msg) => write!(f, "invalid scheme: {msg}"),
            Self::InvalidHost(msg) => write!(f, "invalid host: {msg}"),
            Self::InvalidPort(msg) => write!(f, "invalid port: {msg}"),
            Self::HeaderInjection(msg) => write!(f, "header injection rejected: {msg}"),
            Self::StructuredFieldError(msg) => write!(f, "structured field error: {msg}"),
        }
    }
}

impl std::error::Error for HeaderPolicyError {}

/// Classification of the host component of an origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostKind {
    /// Standard DNS domain name (e.g. `example.com`).
    Domain,
    /// IPv4 literal address (e.g. `127.0.0.1`).
    Ipv4,
    /// IPv6 literal address (e.g. `[::1]`).
    Ipv6,
    /// Opaque or empty host (e.g. `data:`, `about:blank`).
    Opaque,
}

/// A parsed, canonicalized web origin `(scheme, host, port)` per RFC 6454 / WHATWG URL.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ParsedOrigin {
    /// Lowercase ASCII scheme (`http`, `https`, `ws`, `wss`, `file`, etc.).
    pub scheme: String,
    /// Lowercase canonical host (brackets stripped for IPv6, trailing dot trimmed for DNS).
    pub host: String,
    /// Effective port (explicit or default port for known schemes).
    pub port: Option<u16>,
    /// Whether the port was explicitly non-default.
    pub explicit_port: Option<u16>,
    /// Kind of host (DNS, IPv4, IPv6, or Opaque).
    pub host_kind: HostKind,
    /// Whether this origin is opaque (non-network scheme such as `data:` or `about:`).
    pub opaque: bool,
}

impl ParsedOrigin {
    /// Returns the default port for standard web schemes.
    pub fn default_port(scheme: &str) -> Option<u16> {
        match scheme {
            "http" | "ws" => Some(80),
            "https" | "wss" => Some(443),
            "ftp" => Some(21),
            _ => None,
        }
    }

    /// Parses a URL or origin string (e.g. `"https://sub.example.com:8443/path?q=1"`).
    pub fn parse(input: &str) -> Result<Self, HeaderPolicyError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(HeaderPolicyError::InvalidOrigin("empty input".into()));
        }
        let Some(colon_idx) = trimmed.find(':') else {
            return Err(HeaderPolicyError::InvalidScheme(trimmed.into()));
        };
        let raw_scheme = &trimmed[..colon_idx];
        if raw_scheme.is_empty()
            || !raw_scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            || !raw_scheme.as_bytes()[0].is_ascii_alphabetic()
        {
            return Err(HeaderPolicyError::InvalidScheme(raw_scheme.into()));
        }
        let scheme = raw_scheme.to_ascii_lowercase();
        let rest = &trimmed[colon_idx + 1..];

        // Opaque schemes (data:, blob:, about:, javascript:, mailto:)
        if !rest.starts_with("//") {
            if scheme == "blob" {
                if let Ok(inner) = Self::parse(rest) {
                    return Ok(inner);
                }
            }
            return Ok(Self {
                scheme,
                host: String::new(),
                port: None,
                explicit_port: None,
                host_kind: HostKind::Opaque,
                opaque: true,
            });
        }

        let after_slashes = &rest[2..];
        let authority_end = after_slashes
            .find(|c| matches!(c, '/' | '?' | '#'))
            .unwrap_or(after_slashes.len());
        let authority = &after_slashes[..authority_end];

        // Strip optional userinfo (`user:pass@`)
        let hostport = match authority.rfind('@') {
            Some(at_idx) => &authority[at_idx + 1..],
            None => authority,
        };

        if hostport.is_empty() {
            if scheme == "file" {
                return Ok(Self {
                    scheme,
                    host: String::new(),
                    port: None,
                    explicit_port: None,
                    host_kind: HostKind::Opaque,
                    opaque: false,
                });
            }
            return Err(HeaderPolicyError::InvalidHost("empty host".into()));
        }

        let (raw_host, port_str, host_kind) = if hostport.starts_with('[') {
            let Some(close_bracket) = hostport.find(']') else {
                return Err(HeaderPolicyError::InvalidHost(hostport.into()));
            };
            let v6 = &hostport[1..close_bracket];
            if !is_valid_ipv6_literal(v6) {
                return Err(HeaderPolicyError::InvalidHost(v6.into()));
            }
            let after_bracket = &hostport[close_bracket + 1..];
            let port_part = if let Some(stripped) = after_bracket.strip_prefix(':') {
                Some(stripped)
            } else if after_bracket.is_empty() {
                None
            } else {
                return Err(HeaderPolicyError::InvalidPort(after_bracket.into()));
            };
            (v6.to_ascii_lowercase(), port_part, HostKind::Ipv6)
        } else {
            let (h, p) = match hostport.rfind(':') {
                Some(idx) => (&hostport[..idx], Some(&hostport[idx + 1..])),
                None => (hostport, None),
            };
            let canonical_h = h.trim_end_matches('.').to_ascii_lowercase();
            if canonical_h.is_empty()
                || canonical_h
                    .bytes()
                    .any(|b| b <= 0x20 || b == 0x7F || matches!(b, b'/' | b'\\' | b'?' | b'#'))
            {
                return Err(HeaderPolicyError::InvalidHost(h.into()));
            }
            let kind = if is_valid_ipv4_literal(&canonical_h) {
                HostKind::Ipv4
            } else {
                HostKind::Domain
            };
            (canonical_h, p, kind)
        };

        let explicit_port = match port_str {
            Some("") | None => None,
            Some(ps) => {
                let parsed: u16 = ps
                    .parse()
                    .map_err(|_| HeaderPolicyError::InvalidPort(ps.into()))?;
                Some(parsed)
            }
        };

        let def_port = Self::default_port(&scheme);
        let effective_port = explicit_port.or(def_port);
        let non_default_port = match (explicit_port, def_port) {
            (Some(ep), Some(dp)) if ep == dp => None,
            (Some(ep), _) => Some(ep),
            (None, _) => None,
        };

        Ok(Self {
            scheme,
            host: raw_host,
            port: effective_port,
            explicit_port: non_default_port,
            host_kind,
            opaque: false,
        })
    }

    /// Serializes this origin as an RFC 6454 ASCII origin string (e.g. `"https://example.com"`).
    pub fn serialize(&self) -> String {
        if self.opaque || self.host.is_empty() {
            return "null".to_string();
        }
        let host_repr = match self.host_kind {
            HostKind::Ipv6 => format!("[{}]", self.host),
            _ => self.host.clone(),
        };
        match self.explicit_port {
            Some(p) => format!("{}://{}:{}", self.scheme, host_repr, p),
            None => format!("{}://{}", self.scheme, host_repr),
        }
    }

    /// Returns true if this origin uses a secure network transport scheme (`https` or `wss`).
    pub fn is_secure_scheme(&self) -> bool {
        matches!(self.scheme.as_str(), "https" | "wss")
    }

    /// Returns true if this origin is a loopback host (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`).
    pub fn is_loopback(&self) -> bool {
        match self.host_kind {
            HostKind::Domain => {
                self.host == "localhost" || self.host.ends_with(".localhost")
            }
            HostKind::Ipv4 => self.host.starts_with("127."),
            HostKind::Ipv6 => is_ipv6_loopback(&self.host),
            HostKind::Opaque => false,
        }
    }

    /// Returns true if this origin is "potentially trustworthy" per W3C Secure Contexts.
    pub fn is_potentially_trustworthy(&self) -> bool {
        if matches!(self.scheme.as_str(), "https" | "wss" | "file" | "about") {
            return true;
        }
        if matches!(self.scheme.as_str(), "http" | "ws") && self.is_loopback() {
            return true;
        }
        false
    }

    /// Checks whether two origins are strictly same-origin (scheme, host, and effective port match).
    pub fn is_same_origin(&self, other: &Self) -> bool {
        if self.opaque || other.opaque {
            return false;
        }
        self.scheme == other.scheme && self.host == other.host && self.port == other.port
    }

    /// Computes the schemeful [`SiteKey`] using the provided [`PublicSuffixTable`].
    pub fn site_key(&self, psl: &PublicSuffixTable) -> SiteKey {
        if self.opaque || self.host.is_empty() {
            return SiteKey::Opaque;
        }
        let normalized_scheme = match self.scheme.as_str() {
            "ws" => "http",
            "wss" => "https",
            other => other,
        };
        match self.host_kind {
            HostKind::Ipv4 | HostKind::Ipv6 => SiteKey::Tuple {
                scheme: normalized_scheme.to_string(),
                registrable_domain: self.host.clone(),
            },
            HostKind::Domain => {
                let reg = psl
                    .etld_plus_one(&self.host)
                    .unwrap_or_else(|| self.host.clone());
                SiteKey::Tuple {
                    scheme: normalized_scheme.to_string(),
                    registrable_domain: reg,
                }
            }
            HostKind::Opaque => SiteKey::Opaque,
        }
    }
}

/// Schemeful site identifier `(scheme, eTLD+1)` per HTML Living Standard / Chrome 88+.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SiteKey {
    /// Non-network or opaque origin that is never same-site with anything else.
    Opaque,
    /// Schemeful site tuple.
    Tuple {
        /// Normalized scheme (`http` or `https`, etc.).
        scheme: String,
        /// Registrable domain (`eTLD+1`) or IP literal.
        registrable_domain: String,
    },
}

/// Validates a dotted-quad IPv4 literal.
fn is_valid_ipv4_literal(s: &str) -> bool {
    let mut parts = s.split('.');
    let mut count = 0usize;
    for part in parts.by_ref() {
        if part.is_empty() || (part.len() > 1 && part.starts_with('0')) {
            return false;
        }
        if part.parse::<u8>().is_err() {
            return false;
        }
        count += 1;
    }
    count == 4
}

/// Validates a textual IPv6 address literal (without surrounding brackets).
fn is_valid_ipv6_literal(s: &str) -> bool {
    if s.is_empty() || s.len() > 45 {
        return false;
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
    {
        return false;
    }
    let double_colons = s.matches("::").count();
    if double_colons > 1 {
        return false;
    }
    if !s.contains(':') {
        return false;
    }
    true
}

/// Checks if a canonical IPv6 string represents loopback (`::1` or `0:0:0:0:0:0:0:1`).
fn is_ipv6_loopback(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if lower == "::1" || lower == "0:0:0:0:0:0:0:1" || lower == "0000:0000:0000:0000:0000:0000:0000:0001" {
        return true;
    }
    if let Some(stripped) = lower.strip_prefix("::ffff:127.") {
        return is_valid_ipv4_literal(&format!("127.{stripped}"));
    }
    false
}

/// Curated Public Suffix List (PSL) engine for accurate `eTLD+1` registrable domain computation.
///
/// Supports standard rules (`co.uk`, `com.au`), wildcard rules (`*.ck`, `*.bd`),
/// exception rules (`!www.ck`), and common private hosting suffixes (`github.io`, `appspot.com`).
#[derive(Debug, Clone)]
pub struct PublicSuffixTable {
    exact_rules: HashSet<String>,
    wildcard_parents: HashSet<String>,
    exception_rules: HashSet<String>,
    include_private: bool,
}

impl Default for PublicSuffixTable {
    fn default() -> Self {
        Self::new(true)
    }
}

impl PublicSuffixTable {
    /// Creates a new `PublicSuffixTable` populated with standard ICANN and optionally private suffixes.
    pub fn new(include_private: bool) -> Self {
        let mut table = Self {
            exact_rules: HashSet::with_capacity(256),
            wildcard_parents: HashSet::with_capacity(32),
            exception_rules: HashSet::with_capacity(16),
            include_private,
        };
        for &rule in ICANN_PUBLIC_SUFFIXES {
            table.add_rule(rule);
        }
        if include_private {
            for &rule in PRIVATE_PUBLIC_SUFFIXES {
                table.add_rule(rule);
            }
        }
        table
    }

    /// Adds a single PSL rule (`example`, `*.example`, or `!sub.example`).
    pub fn add_rule(&mut self, raw_rule: &str) {
        let trimmed = raw_rule.trim().to_ascii_lowercase();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            return;
        }
        if let Some(exc) = trimmed.strip_prefix('!') {
            self.exception_rules.insert(exc.to_string());
        } else if let Some(wild) = trimmed.strip_prefix("*.") {
            self.wildcard_parents.insert(wild.to_string());
        } else {
            self.exact_rules.insert(trimmed);
        }
    }

    /// Returns whether private suffixes (e.g. `github.io`, `vercel.app`) are active.
    pub fn includes_private_suffixes(&self) -> bool {
        self.include_private
    }

    /// Finds the matching public suffix length (in labels) for `domain`.
    pub fn public_suffix_label_count(&self, domain: &str) -> usize {
        let clean = domain.trim().trim_end_matches('.').to_ascii_lowercase();
        if clean.is_empty() {
            return 0;
        }
        let labels: Vec<&str> = clean.split('.').collect();
        let n = labels.len();
        let mut best_len = 1usize; // Implicit `*` prevailing rule per PSL spec

        for start in 0..n {
            let candidate = labels[start..].join(".");
            let cand_len = n - start;

            if self.exception_rules.contains(&candidate) {
                // Exception rule always wins and strips the leftmost label of the exception.
                return cand_len.saturating_sub(1).max(1);
            }
            if self.exact_rules.contains(&candidate) && cand_len >= best_len {
                best_len = cand_len;
            }
            if start > 0 {
                // Check wildcard `*.candidate` which matches `labels[start-1].candidate`
                if self.wildcard_parents.contains(&candidate) && (cand_len + 1) > best_len {
                    best_len = cand_len + 1;
                }
            }
        }
        best_len
    }

    /// Computes the registrable domain (`eTLD+1`) for a DNS hostname.
    ///
    /// Returns `None` if `domain` is itself a public suffix, an IP address, or empty.
    pub fn etld_plus_one(&self, domain: &str) -> Option<String> {
        let clean = domain.trim().trim_end_matches('.').to_ascii_lowercase();
        if clean.is_empty() || is_valid_ipv4_literal(&clean) || is_valid_ipv6_literal(&clean) {
            return None;
        }
        let labels: Vec<&str> = clean.split('.').collect();
        if labels.iter().any(|l| l.is_empty()) {
            return None;
        }
        let suffix_labels = self.public_suffix_label_count(&clean);
        if labels.len() <= suffix_labels {
            return None;
        }
        let start = labels.len() - suffix_labels - 1;
        Some(labels[start..].join("."))
    }
}

/// Convenience helper computing `eTLD+1` with the default [`PublicSuffixTable`].
pub fn etld_plus_one(domain: &str) -> Option<String> {
    PublicSuffixTable::default().etld_plus_one(domain)
}

/// Curated ICANN Public Suffix List entries covering major single- and multi-label TLDs.
const ICANN_PUBLIC_SUFFIXES: &[&str] = &[
    // Generic & sponsored TLDs
    "com", "org", "net", "edu", "gov", "mil", "int", "info", "biz", "name", "pro",
    "io", "dev", "app", "page", "ai", "co", "me", "tv", "cc", "gg", "xyz", "tech",
    "cloud", "site", "online", "store", "blog", "news", "media", "design", "live",
    "studio", "digital", "network", "systems", "solutions", "services", "agency",
    // Country-code TLDs and major multi-label SLDs
    "uk", "co.uk", "org.uk", "ac.uk", "gov.uk", "me.uk", "net.uk", "plc.uk", "ltd.uk", "sch.uk",
    "au", "com.au", "net.au", "org.au", "edu.au", "gov.au", "asn.au", "id.au",
    "nz", "co.nz", "net.nz", "org.nz", "govt.nz", "ac.nz", "school.nz", "geek.nz",
    "jp", "co.jp", "ne.jp", "or.jp", "ac.jp", "go.jp", "ed.jp", "gr.jp", "lg.jp", "ad.jp",
    "in", "co.in", "net.in", "org.in", "gen.in", "firm.in", "ind.in", "nic.in", "ac.in", "edu.in", "res.in", "gov.in", "mil.in",
    "cn", "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn", "ac.cn",
    "hk", "com.hk", "edu.hk", "gov.hk", "idv.hk", "net.hk", "org.hk",
    "tw", "com.tw", "org.tw", "net.tw", "edu.tw", "gov.tw", "idv.tw",
    "kr", "co.kr", "ne.kr", "or.kr", "re.kr", "pe.kr", "go.kr", "mil.kr", "ac.kr", "hs.kr", "ms.kr", "es.kr", "sc.kr", "kg.kr",
    "sg", "com.sg", "net.sg", "org.sg", "gov.sg", "edu.sg",
    "br", "com.br", "net.br", "org.br", "gov.br", "edu.br", "ind.br", "inf.br",
    "mx", "com.mx", "org.mx", "gob.mx", "edu.mx", "net.mx",
    "ar", "com.ar", "net.ar", "org.ar", "gob.ar", "edu.ar",
    "za", "co.za", "org.za", "net.za", "gov.za", "ac.za", "edu.za", "web.za",
    "il", "co.il", "org.il", "net.il", "ac.il", "gov.il", "muni.il", "idf.il",
    "tr", "com.tr", "net.tr", "org.tr", "gov.tr", "edu.tr", "gen.tr", "biz.tr",
    "ua", "com.ua", "net.ua", "org.ua", "gov.ua", "edu.ua", "kiev.ua",
    "pl", "com.pl", "net.pl", "org.pl", "gov.pl", "edu.pl", "info.pl", "waw.pl",
    "de", "fr", "nl", "be", "ch", "at", "it", "es", "com.es", "nom.es", "org.es", "gob.es", "edu.es",
    "pt", "com.pt", "edu.pt", "gov.pt", "int.pt", "net.pt", "nome.pt", "org.pt",
    "se", "no", "dk", "fi", "is", "ie", "ca", "us", "ru", "com.ru", "net.ru", "org.ru",
    "my", "com.my", "net.my", "org.my", "gov.my", "edu.my",
    "id", "co.id", "or.id", "ac.id", "go.id", "web.id", "my.id", "sch.id",
    "th", "co.th", "or.th", "ac.th", "go.th", "in.th", "mi.th", "net.th",
    "vn", "com.vn", "net.vn", "org.vn", "edu.vn", "gov.vn", "int.vn", "ac.vn", "biz.vn",
    "ph", "com.ph", "net.ph", "org.ph", "gov.ph", "edu.ph",
    "pk", "com.pk", "net.pk", "org.pk", "gov.pk", "edu.pk",
    "eg", "com.eg", "edu.eg", "eun.eg", "gov.eg", "mil.eg", "name.eg", "net.eg", "org.eg", "sci.eg",
    "ng", "com.ng", "org.ng", "gov.ng", "edu.ng", "net.ng",
    "ke", "co.ke", "or.ke", "ne.ke", "go.ke", "ac.ke", "sc.ke", "me.ke",
    // Wildcard and exception PSL examples (RFC / Mozilla PSL standard)
    "*.ck", "!www.ck",
    "*.bd", "*.kh", "*.kw", "*.mm", "*.np", "*.pg", "*.ye",
    "*.kawasaki.jp", "!city.kawasaki.jp",
    "*.kobe.jp", "!city.kobe.jp",
    "*.nagoya.jp", "!city.nagoya.jp",
    "*.sapporo.jp", "!city.sapporo.jp",
    "*.sendai.jp", "!city.sendai.jp",
    "*.yokohama.jp", "!city.yokohama.jp",
];

/// Private hosting suffixes recognized by Chrome's Public Suffix List.
const PRIVATE_PUBLIC_SUFFIXES: &[&str] = &[
    "github.io",
    "gitlab.io",
    "githubusercontent.com",
    "appspot.com",
    "blogspot.com",
    "firebaseapp.com",
    "web.app",
    "run.app",
    "cloudfunctions.net",
    "googleusercontent.com",
    "cloudfront.net",
    "amazonaws.com",
    "s3.amazonaws.com",
    "s3-us-west-2.amazonaws.com",
    "execute-api.us-east-1.amazonaws.com",
    "pages.dev",
    "workers.dev",
    "r2.dev",
    "vercel.app",
    "now.sh",
    "netlify.app",
    "netlify.com",
    "herokuapp.com",
    "herokudns.com",
    "azurewebsites.net",
    "azurestaticapps.net",
    "blob.core.windows.net",
    "fly.dev",
    "onrender.com",
    "railway.app",
    "surge.sh",
    "glitch.me",
    "repl.co",
    "deno.dev",
    "fastly.net",
    "akamaized.net",
];

// ============================================================================
// SECTION 2: FETCH METADATA (`Sec-Fetch-*`) (G-02)
// ============================================================================

/// `Sec-Fetch-Dest` destination values per W3C Fetch Specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FetchDestination {
    Audio,
    AudioWorklet,
    Document,
    Embed,
    Empty,
    FencedFrame,
    Font,
    Frame,
    Iframe,
    Image,
    Json,
    Manifest,
    Object,
    PaintWorklet,
    Report,
    Script,
    ServiceWorker,
    SharedWorker,
    Style,
    Track,
    Video,
    WebIdentity,
    Worker,
    Xslt,
}

impl FetchDestination {
    /// Returns the exact W3C wire token for `Sec-Fetch-Dest`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::AudioWorklet => "audioworklet",
            Self::Document => "document",
            Self::Embed => "embed",
            Self::Empty => "empty",
            Self::FencedFrame => "fencedframe",
            Self::Font => "font",
            Self::Frame => "frame",
            Self::Iframe => "iframe",
            Self::Image => "image",
            Self::Json => "json",
            Self::Manifest => "manifest",
            Self::Object => "object",
            Self::PaintWorklet => "paintworklet",
            Self::Report => "report",
            Self::Script => "script",
            Self::ServiceWorker => "serviceworker",
            Self::SharedWorker => "sharedworker",
            Self::Style => "style",
            Self::Track => "track",
            Self::Video => "video",
            Self::WebIdentity => "webidentity",
            Self::Worker => "worker",
            Self::Xslt => "xslt",
        }
    }

    /// Parses a `Sec-Fetch-Dest` token (case-insensitive).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "audio" => Some(Self::Audio),
            "audioworklet" => Some(Self::AudioWorklet),
            "document" => Some(Self::Document),
            "embed" => Some(Self::Embed),
            "empty" => Some(Self::Empty),
            "fencedframe" => Some(Self::FencedFrame),
            "font" => Some(Self::Font),
            "frame" => Some(Self::Frame),
            "iframe" => Some(Self::Iframe),
            "image" => Some(Self::Image),
            "json" => Some(Self::Json),
            "manifest" => Some(Self::Manifest),
            "object" => Some(Self::Object),
            "paintworklet" => Some(Self::PaintWorklet),
            "report" => Some(Self::Report),
            "script" => Some(Self::Script),
            "serviceworker" => Some(Self::ServiceWorker),
            "sharedworker" => Some(Self::SharedWorker),
            "style" => Some(Self::Style),
            "track" => Some(Self::Track),
            "video" => Some(Self::Video),
            "webidentity" => Some(Self::WebIdentity),
            "worker" => Some(Self::Worker),
            "xslt" => Some(Self::Xslt),
            _ => None,
        }
    }

    /// Returns true if this destination is a navigation request.
    pub fn is_navigation(self) -> bool {
        matches!(
            self,
            Self::Document | Self::Iframe | Self::Frame | Self::FencedFrame | Self::Embed | Self::Object
        )
    }

    /// Returns true if this destination is a script-like execution context.
    pub fn is_script_like(self) -> bool {
        matches!(
            self,
            Self::Script
                | Self::Worker
                | Self::SharedWorker
                | Self::ServiceWorker
                | Self::AudioWorklet
                | Self::PaintWorklet
        )
    }

    /// Returns Chrome's default `Accept` header value for this destination.
    pub fn chrome_accept_header(self) -> &'static str {
        match self {
            Self::Document | Self::Iframe | Self::Frame | Self::FencedFrame => {
                "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7"
            }
            Self::Image => {
                "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8"
            }
            Self::Style => "text/css,*/*;q=0.1",
            Self::Json => "application/json,*/*;q=0.8",
            Self::Xslt => "text/xml,application/xml,application/xhtml+xml,*/*;q=0.1",
            _ => "*/*",
        }
    }

    /// Returns the default RFC 9218 `Priority` header value Chrome sends for this destination.
    pub fn chrome_priority_header(self) -> &'static str {
        match self {
            Self::Document | Self::Iframe | Self::Frame => "u=0, i",
            Self::Style | Self::Font => "u=0",
            Self::Script | Self::Worker | Self::SharedWorker | Self::ServiceWorker => "u=1",
            Self::Image | Self::Audio | Self::Video => "u=2, i",
            Self::Empty | Self::Json => "u=1, i",
            _ => "u=4, i",
        }
    }
}

/// `Sec-Fetch-Mode` request mode per W3C Fetch Specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FetchMode {
    Cors,
    Navigate,
    NoCors,
    SameOrigin,
    WebSocket,
}

impl FetchMode {
    /// Returns the exact W3C wire token for `Sec-Fetch-Mode`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cors => "cors",
            Self::Navigate => "navigate",
            Self::NoCors => "no-cors",
            Self::SameOrigin => "same-origin",
            Self::WebSocket => "websocket",
        }
    }

    /// Parses a `Sec-Fetch-Mode` token.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cors" => Some(Self::Cors),
            "navigate" => Some(Self::Navigate),
            "no-cors" => Some(Self::NoCors),
            "same-origin" => Some(Self::SameOrigin),
            "websocket" => Some(Self::WebSocket),
            _ => None,
        }
    }
}

/// `Sec-Fetch-Site` relationship between initiator origin and target origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FetchSite {
    /// Same scheme, host, and port.
    SameOrigin,
    /// Different origin, but same schemeful `eTLD+1`.
    SameSite,
    /// Different schemeful `eTLD+1` (or opaque initiator).
    CrossSite,
    /// Direct user-initiated navigation (omnibox, bookmark, new tab).
    None,
}

impl FetchSite {
    /// Returns the exact W3C wire token for `Sec-Fetch-Site`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SameOrigin => "same-origin",
            Self::SameSite => "same-site",
            Self::CrossSite => "cross-site",
            Self::None => "none",
        }
    }

    /// Parses a `Sec-Fetch-Site` token.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "same-origin" => Some(Self::SameOrigin),
            "same-site" => Some(Self::SameSite),
            "cross-site" => Some(Self::CrossSite),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    /// Combines the current site classification with a redirect hop's site classification.
    ///
    /// Per W3C Fetch Metadata §2.1, a redirect chain downgrades monotonically:
    /// `CrossSite` > `SameSite` > `SameOrigin`. `None` remains `None` only if the
    /// user-initiated navigation hasn't crossed sites; once any hop is cross-site it
    /// stays `CrossSite`.
    pub fn combine_redirect_hop(self, hop: Self) -> Self {
        match (self, hop) {
            (Self::CrossSite, _) | (_, Self::CrossSite) => Self::CrossSite,
            (Self::None, other) => other,
            (other, Self::None) => other,
            (Self::SameSite, _) | (_, Self::SameSite) => Self::SameSite,
            (Self::SameOrigin, Self::SameOrigin) => Self::SameOrigin,
        }
    }
}

/// Classifies `Sec-Fetch-Site` between an optional initiator origin and a target origin.
pub fn classify_fetch_site(
    initiator: Option<&ParsedOrigin>,
    target: &ParsedOrigin,
    psl: &PublicSuffixTable,
) -> FetchSite {
    let Some(init) = initiator else {
        return FetchSite::None;
    };
    if init.is_same_origin(target) {
        return FetchSite::SameOrigin;
    }
    let init_site = init.site_key(psl);
    let target_site = target.site_key(psl);
    match (init_site, target_site) {
        (SiteKey::Tuple { scheme: s1, registrable_domain: d1 }, SiteKey::Tuple { scheme: s2, registrable_domain: d2 })
            if s1 == s2 && d1 == d2 =>
        {
            FetchSite::SameSite
        }
        _ => FetchSite::CrossSite,
    }
}

/// Storage access status for `Sec-Fetch-Storage-Access` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageAccessState {
    /// No storage access context (omit header).
    Omit,
    /// Cross-site context without storage access permission.
    None,
    /// Cross-site context with permission granted but not activated.
    Inactive,
    /// Cross-site context with active storage access.
    Active,
}

impl StorageAccessState {
    /// Returns the wire value if the header should be emitted.
    pub fn as_header_value(self) -> Option<&'static str> {
        match self {
            Self::Omit => None,
            Self::None => Some("none"),
            Self::Inactive => Some("inactive"),
            Self::Active => Some("active"),
        }
    }
}

/// Complete W3C Fetch Metadata bundle for a single HTTP request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchMetadata {
    /// `Sec-Fetch-Dest`
    pub dest: FetchDestination,
    /// `Sec-Fetch-Mode`
    pub mode: FetchMode,
    /// `Sec-Fetch-Site`
    pub site: FetchSite,
    /// Whether this navigation was triggered by user activation (`Sec-Fetch-User: ?1`).
    pub user_activated: bool,
    /// Optional `Sec-Fetch-Storage-Access` state.
    pub storage_access: StorageAccessState,
    /// Optional `Sec-Purpose` (e.g. `"prefetch"` or `"prefetch;prerender"`).
    pub purpose: Option<String>,
}

impl FetchMetadata {
    /// Creates a `FetchMetadata` for a top-level user navigation (omnibox / link click).
    pub fn top_level_navigation(
        initiator: Option<&ParsedOrigin>,
        target: &ParsedOrigin,
        user_activated: bool,
        psl: &PublicSuffixTable,
    ) -> Self {
        Self {
            dest: FetchDestination::Document,
            mode: FetchMode::Navigate,
            site: classify_fetch_site(initiator, target, psl),
            user_activated,
            storage_access: StorageAccessState::Omit,
            purpose: None,
        }
    }

    /// Creates a `FetchMetadata` for a subresource fetch (script, image, stylesheet, XHR, etc.).
    pub fn subresource(
        dest: FetchDestination,
        mode: FetchMode,
        initiator: Option<&ParsedOrigin>,
        target: &ParsedOrigin,
        psl: &PublicSuffixTable,
    ) -> Self {
        Self {
            dest,
            mode,
            site: classify_fetch_site(initiator, target, psl),
            user_activated: false,
            storage_access: StorageAccessState::Omit,
            purpose: None,
        }
    }

    /// Applies a redirect hop from `previous_target` to `new_target`, updating `Sec-Fetch-Site`.
    pub fn apply_redirect(
        &mut self,
        initiator: Option<&ParsedOrigin>,
        new_target: &ParsedOrigin,
        psl: &PublicSuffixTable,
    ) {
        let hop_site = classify_fetch_site(initiator, new_target, psl);
        self.site = self.site.combine_redirect_hop(hop_site);
    }

    /// Emits the `Sec-Fetch-*` headers (only sent to potentially trustworthy origins per spec).
    pub fn to_headers(&self, target: &ParsedOrigin) -> Vec<(String, String)> {
        if !target.is_potentially_trustworthy() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(6);
        out.push(("Sec-Fetch-Site".to_string(), self.site.as_str().to_string()));
        out.push(("Sec-Fetch-Mode".to_string(), self.mode.as_str().to_string()));
        if self.user_activated && self.mode == FetchMode::Navigate {
            out.push(("Sec-Fetch-User".to_string(), "?1".to_string()));
        }
        out.push(("Sec-Fetch-Dest".to_string(), self.dest.as_str().to_string()));
        if let Some(sa) = self.storage_access.as_header_value() {
            out.push(("Sec-Fetch-Storage-Access".to_string(), sa.to_string()));
        }
        if let Some(ref purpose) = self.purpose {
            out.push(("Sec-Purpose".to_string(), purpose.clone()));
        }
        out
    }
}

// ============================================================================
// SECTION 3: USER-AGENT CLIENT HINTS (`Sec-CH-UA*`) & RFC 8941 (G-03)
// ============================================================================

/// A single `(brand, version)` pair in a `Sec-CH-UA` or `Sec-CH-UA-Full-Version-List` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrandVersion {
    /// Brand display string (e.g. `"Chromium"`, `"Google Chrome"`, `"Not)A;Brand"`).
    pub brand: String,
    /// Major or full version string (e.g. `"131"` or `"131.0.6778.85"`).
    pub version: String,
}

impl BrandVersion {
    /// Creates a new `BrandVersion`.
    pub fn new(brand: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            brand: brand.into(),
            version: version.into(),
        }
    }

    /// Serializes this brand entry as an RFC 8941 Structured Field Item (`"Brand";v="Ver"`).
    pub fn to_sf_item(&self) -> String {
        format!("{};v={}", sf_quote_string(&self.brand), sf_quote_string(&self.version))
    }
}

/// Escapes and quotes a string as an RFC 8941 `sf-string`.
pub fn sf_quote_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' | '"' => {
                out.push('\\');
                out.push(ch);
            }
            c if c.is_ascii() && (c as u8) >= 0x20 && (c as u8) <= 0x7E => out.push(c),
            _ => out.push(' '),
        }
    }
    out.push('"');
    out
}

/// Formats a boolean as an RFC 8941 `sf-boolean` (`?1` or `?0`).
pub fn sf_bool(v: bool) -> &'static str {
    if v { "?1" } else { "?0" }
}

/// Formats a list of `BrandVersion` items as an RFC 8941 `sf-list`.
pub fn format_brand_list(brands: &[BrandVersion]) -> String {
    brands
        .iter()
        .map(BrandVersion::to_sf_item)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Generates Chrome's deterministic GREASE brand entry for a given Chromium major version
/// following the WICG UA-CH GREASE algorithm (Chromium `components/embedder_support/user_agent_utils.cc`).
pub fn chrome_grease_brand(major_version: u32, full_version: bool) -> BrandVersion {
    const GREASE_CHARS: [char; 11] = [' ', '(', ':', '-', '.', '/', ')', ';', '=', '?', '_'];
    const GREASE_VERSIONS: [&str; 3] = ["8", "99", "24"];

    let idx1 = (major_version as usize) % GREASE_CHARS.len();
    let idx2 = ((major_version as usize) + 1) % GREASE_CHARS.len();
    let c1 = GREASE_CHARS[idx1];
    let c2 = GREASE_CHARS[idx2];
    let brand = format!("Not{c1}A{c2}Brand");
    let base_ver = GREASE_VERSIONS[(major_version as usize) % GREASE_VERSIONS.len()];
    let version = if full_version {
        format!("{base_ver}.0.0.0")
    } else {
        base_ver.to_string()
    };
    BrandVersion { brand, version }
}

/// Permutes a 3-element brand list using Chrome's version-seeded permutation table.
pub fn chrome_permute_brands(major_version: u32, brands: [BrandVersion; 3]) -> Vec<BrandVersion> {
    const PERMS: [[usize; 3]; 6] = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    let order = PERMS[(major_version as usize) % PERMS.len()];
    let [b0, b1, b2] = brands;
    let pool = [b0, b1, b2];
    vec![
        pool[order[0]].clone(),
        pool[order[1]].clone(),
        pool[order[2]].clone(),
    ]
}

/// High-entropy and low-entropy Client Hint tokens negotiated via `Accept-CH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ClientHintToken {
    SecChUa,
    SecChUaMobile,
    SecChUaPlatform,
    SecChUaPlatformVersion,
    SecChUaArch,
    SecChUaBitness,
    SecChUaModel,
    SecChUaFullVersionList,
    SecChUaWow64,
    SecChUaFormFactors,
    SecChPrefersColorScheme,
    SecChPrefersReducedMotion,
    DeviceMemory,
    Dpr,
    ViewportWidth,
    SaveData,
}

impl ClientHintToken {
    /// Returns the canonical HTTP header name for this client hint.
    pub fn header_name(self) -> &'static str {
        match self {
            Self::SecChUa => "Sec-CH-UA",
            Self::SecChUaMobile => "Sec-CH-UA-Mobile",
            Self::SecChUaPlatform => "Sec-CH-UA-Platform",
            Self::SecChUaPlatformVersion => "Sec-CH-UA-Platform-Version",
            Self::SecChUaArch => "Sec-CH-UA-Arch",
            Self::SecChUaBitness => "Sec-CH-UA-Bitness",
            Self::SecChUaModel => "Sec-CH-UA-Model",
            Self::SecChUaFullVersionList => "Sec-CH-UA-Full-Version-List",
            Self::SecChUaWow64 => "Sec-CH-UA-WoW64",
            Self::SecChUaFormFactors => "Sec-CH-UA-Form-Factors",
            Self::SecChPrefersColorScheme => "Sec-CH-Prefers-Color-Scheme",
            Self::SecChPrefersReducedMotion => "Sec-CH-Prefers-Reduced-Motion",
            Self::DeviceMemory => "Device-Memory",
            Self::Dpr => "DPR",
            Self::ViewportWidth => "Viewport-Width",
            Self::SaveData => "Save-Data",
        }
    }

    /// Parses a token from an `Accept-CH` or `Critical-CH` header list (case-insensitive).
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "sec-ch-ua" => Some(Self::SecChUa),
            "sec-ch-ua-mobile" => Some(Self::SecChUaMobile),
            "sec-ch-ua-platform" => Some(Self::SecChUaPlatform),
            "sec-ch-ua-platform-version" => Some(Self::SecChUaPlatformVersion),
            "sec-ch-ua-arch" => Some(Self::SecChUaArch),
            "sec-ch-ua-bitness" => Some(Self::SecChUaBitness),
            "sec-ch-ua-model" => Some(Self::SecChUaModel),
            "sec-ch-ua-full-version-list" => Some(Self::SecChUaFullVersionList),
            "sec-ch-ua-wow64" => Some(Self::SecChUaWow64),
            "sec-ch-ua-form-factors" => Some(Self::SecChUaFormFactors),
            "sec-ch-prefers-color-scheme" => Some(Self::SecChPrefersColorScheme),
            "sec-ch-prefers-reduced-motion" => Some(Self::SecChPrefersReducedMotion),
            "device-memory" | "sec-ch-device-memory" => Some(Self::DeviceMemory),
            "dpr" | "sec-ch-dpr" => Some(Self::Dpr),
            "viewport-width" | "sec-ch-viewport-width" => Some(Self::ViewportWidth),
            "save-data" => Some(Self::SaveData),
            _ => None,
        }
    }

    /// Returns true if this hint is a low-entropy hint sent by default without `Accept-CH`.
    pub fn is_low_entropy(self) -> bool {
        matches!(
            self,
            Self::SecChUa | Self::SecChUaMobile | Self::SecChUaPlatform
        )
    }
}

/// Parses an `Accept-CH` or `Critical-CH` response header value into known [`ClientHintToken`]s.
pub fn parse_accept_ch(header_value: &str) -> BTreeSet<ClientHintToken> {
    let mut set = BTreeSet::new();
    for raw in header_value.split(',') {
        let token = raw.split(';').next().unwrap_or("").trim();
        if let Some(hint) = ClientHintToken::parse(token) {
            set.insert(hint);
        }
    }
    set
}

/// Complete User-Agent & Client Hints profile aligned with Chrome desktop/mobile builds.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientHintsProfile {
    /// Chromium major version (e.g. 131).
    pub major_version: u32,
    /// Full version string (e.g. `"131.0.6778.85"`).
    pub full_version: String,
    /// Primary browser brand (e.g. `"Google Chrome"` or `"Chromium"`).
    pub primary_brand: String,
    /// Platform name (`"Windows"`, `"macOS"`, `"Linux"`, `"Android"`).
    pub platform: String,
    /// Platform version (`"15.0.0"`, `"14.6.1"`, `"6.8.0"`, `"14.0.0"`).
    pub platform_version: String,
    /// CPU architecture (`"x86"`, `"arm"`).
    pub architecture: String,
    /// CPU bitness (`"64"`, `"32"`).
    pub bitness: String,
    /// Mobile flag (`?1` on phones/tablets, `?0` on desktop).
    pub mobile: bool,
    /// Device model (empty on desktop, e.g. `"Pixel 8"` on Android).
    pub model: String,
    /// WoW64 flag (Windows 32-bit on 64-bit).
    pub wow64: bool,
    /// Form factors (`["Desktop"]` or `["Mobile"]`).
    pub form_factors: Vec<String>,
    /// Preferred color scheme (`"light"` or `"dark"`).
    pub prefers_color_scheme: String,
    /// Preferred reduced motion (`"no-preference"` or `"reduce"`).
    pub prefers_reduced_motion: String,
    /// Approximate device memory in GiB (power of 2, clamped to 0.25..=8.0).
    pub device_memory_gb: f32,
    /// Device pixel ratio.
    pub dpr: f32,
    /// Viewport width in CSS pixels.
    pub viewport_width: u32,
    /// Whether `Save-Data: on` is active.
    pub save_data: bool,
    /// Reduced Chrome `User-Agent` string.
    pub user_agent: String,
}

impl ClientHintsProfile {
    /// Builds a Chrome-aligned Windows x64 desktop profile for the given Chromium major version.
    pub fn chrome_windows(major_version: u32) -> Self {
        let full_version = format!("{major_version}.0.0.0");
        Self {
            major_version,
            full_version,
            primary_brand: "Google Chrome".to_string(),
            platform: "Windows".to_string(),
            platform_version: "15.0.0".to_string(),
            architecture: "x86".to_string(),
            bitness: "64".to_string(),
            mobile: false,
            model: String::new(),
            wow64: false,
            form_factors: vec!["Desktop".to_string()],
            prefers_color_scheme: "light".to_string(),
            prefers_reduced_motion: "no-preference".to_string(),
            device_memory_gb: 8.0,
            dpr: 1.0,
            viewport_width: 1440,
            save_data: false,
            user_agent: format!(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major_version}.0.0.0 Safari/537.36"
            ),
        }
    }

    /// Builds a Chrome-aligned macOS arm64 desktop profile.
    pub fn chrome_macos(major_version: u32) -> Self {
        let full_version = format!("{major_version}.0.0.0");
        Self {
            major_version,
            full_version,
            primary_brand: "Google Chrome".to_string(),
            platform: "macOS".to_string(),
            platform_version: "14.6.1".to_string(),
            architecture: "arm".to_string(),
            bitness: "64".to_string(),
            mobile: false,
            model: String::new(),
            wow64: false,
            form_factors: vec!["Desktop".to_string()],
            prefers_color_scheme: "light".to_string(),
            prefers_reduced_motion: "no-preference".to_string(),
            device_memory_gb: 8.0,
            dpr: 2.0,
            viewport_width: 1440,
            save_data: false,
            user_agent: format!(
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major_version}.0.0.0 Safari/537.36"
            ),
        }
    }

    /// Builds a Chrome-aligned Linux x64 desktop profile.
    pub fn chrome_linux(major_version: u32) -> Self {
        let full_version = format!("{major_version}.0.0.0");
        Self {
            major_version,
            full_version,
            primary_brand: "Google Chrome".to_string(),
            platform: "Linux".to_string(),
            platform_version: "6.8.0".to_string(),
            architecture: "x86".to_string(),
            bitness: "64".to_string(),
            mobile: false,
            model: String::new(),
            wow64: false,
            form_factors: vec!["Desktop".to_string()],
            prefers_color_scheme: "light".to_string(),
            prefers_reduced_motion: "no-preference".to_string(),
            device_memory_gb: 8.0,
            dpr: 1.0,
            viewport_width: 1440,
            save_data: false,
            user_agent: format!(
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major_version}.0.0.0 Safari/537.36"
            ),
        }
    }

    /// Builds a Chrome-aligned Android mobile profile.
    pub fn chrome_android(major_version: u32) -> Self {
        let full_version = format!("{major_version}.0.0.0");
        Self {
            major_version,
            full_version,
            primary_brand: "Google Chrome".to_string(),
            platform: "Android".to_string(),
            platform_version: "14.0.0".to_string(),
            architecture: "arm".to_string(),
            bitness: "64".to_string(),
            mobile: true,
            model: "Pixel 8".to_string(),
            wow64: false,
            form_factors: vec!["Mobile".to_string()],
            prefers_color_scheme: "light".to_string(),
            prefers_reduced_motion: "no-preference".to_string(),
            device_memory_gb: 8.0,
            dpr: 2.625,
            viewport_width: 412,
            save_data: false,
            user_agent: format!(
                "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major_version}.0.0.0 Mobile Safari/537.36"
            ),
        }
    }

    /// Computes the `Sec-CH-UA` structured header value with GREASE brand rotation.
    pub fn sec_ch_ua(&self) -> String {
        let major_str = self.major_version.to_string();
        let brands = chrome_permute_brands(
            self.major_version,
            [
                chrome_grease_brand(self.major_version, false),
                BrandVersion::new("Chromium", major_str.clone()),
                BrandVersion::new(self.primary_brand.clone(), major_str),
            ],
        );
        format_brand_list(&brands)
    }

    /// Computes the `Sec-CH-UA-Full-Version-List` structured header value.
    pub fn sec_ch_ua_full_version_list(&self) -> String {
        let brands = chrome_permute_brands(
            self.major_version,
            [
                chrome_grease_brand(self.major_version, true),
                BrandVersion::new("Chromium", self.full_version.clone()),
                BrandVersion::new(self.primary_brand.clone(), self.full_version.clone()),
            ],
        );
        format_brand_list(&brands)
    }

    /// Computes the `Sec-CH-UA-Mobile` header value (`?0` or `?1`).
    pub fn sec_ch_ua_mobile(&self) -> &'static str {
        sf_bool(self.mobile)
    }

    /// Computes the `Sec-CH-UA-Platform` header value (e.g. `"Windows"`).
    pub fn sec_ch_ua_platform(&self) -> String {
        sf_quote_string(&self.platform)
    }

    /// Formats a specific [`ClientHintToken`] value for this profile.
    pub fn format_hint(&self, token: ClientHintToken) -> Option<String> {
        match token {
            ClientHintToken::SecChUa => Some(self.sec_ch_ua()),
            ClientHintToken::SecChUaMobile => Some(self.sec_ch_ua_mobile().to_string()),
            ClientHintToken::SecChUaPlatform => Some(self.sec_ch_ua_platform()),
            ClientHintToken::SecChUaPlatformVersion => Some(sf_quote_string(&self.platform_version)),
            ClientHintToken::SecChUaArch => Some(sf_quote_string(&self.architecture)),
            ClientHintToken::SecChUaBitness => Some(sf_quote_string(&self.bitness)),
            ClientHintToken::SecChUaModel => Some(sf_quote_string(&self.model)),
            ClientHintToken::SecChUaFullVersionList => Some(self.sec_ch_ua_full_version_list()),
            ClientHintToken::SecChUaWow64 => Some(sf_bool(self.wow64).to_string()),
            ClientHintToken::SecChUaFormFactors => Some(
                self.form_factors
                    .iter()
                    .map(|f| sf_quote_string(f))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            ClientHintToken::SecChPrefersColorScheme => {
                Some(sf_quote_string(&self.prefers_color_scheme))
            }
            ClientHintToken::SecChPrefersReducedMotion => {
                Some(sf_quote_string(&self.prefers_reduced_motion))
            }
            ClientHintToken::DeviceMemory => Some(format!("{}", self.device_memory_gb)),
            ClientHintToken::Dpr => Some(format!("{:.2}", self.dpr).trim_end_matches('0').trim_end_matches('.').to_string()),
            ClientHintToken::ViewportWidth => Some(self.viewport_width.to_string()),
            ClientHintToken::SaveData => {
                if self.save_data {
                    Some("on".to_string())
                } else {
                    None
                }
            }
        }
    }

    /// Emits low-entropy hints plus any opted-in high-entropy hints for a trustworthy origin.
    pub fn to_headers(
        &self,
        target: &ParsedOrigin,
        opted_in: &BTreeSet<ClientHintToken>,
    ) -> Vec<(String, String)> {
        if !target.is_potentially_trustworthy() {
            return Vec::new();
        }
        let mut out = vec![
            ("Sec-CH-UA".to_string(), self.sec_ch_ua()),
            (
                "Sec-CH-UA-Mobile".to_string(),
                self.sec_ch_ua_mobile().to_string(),
            ),
            (
                "Sec-CH-UA-Platform".to_string(),
                self.sec_ch_ua_platform(),
            ),
        ];
        for &hint in opted_in {
            if hint.is_low_entropy() {
                continue;
            }
            if let Some(val) = self.format_hint(hint) {
                out.push((hint.header_name().to_string(), val));
            }
        }
        out
    }
}

/// Per-origin cache of server-requested `Accept-CH` high-entropy Client Hints.
#[derive(Debug, Default, Clone)]
pub struct ClientHintsCache {
    entries: HashMap<String, BTreeSet<ClientHintToken>>,
}

impl ClientHintsCache {
    /// Creates an empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Updates the cache from an `Accept-CH` response header on a trustworthy origin.
    pub fn update_from_response(&mut self, origin: &ParsedOrigin, accept_ch_value: &str) {
        if !origin.is_potentially_trustworthy() {
            return;
        }
        let key = origin.serialize();
        let parsed = parse_accept_ch(accept_ch_value);
        if parsed.is_empty() {
            self.entries.remove(&key);
        } else {
            self.entries.insert(key, parsed);
        }
    }

    /// Returns the set of opted-in client hints for an origin (empty if none).
    pub fn hints_for(&self, origin: &ParsedOrigin) -> BTreeSet<ClientHintToken> {
        if !origin.is_potentially_trustworthy() {
            return BTreeSet::new();
        }
        self.entries
            .get(&origin.serialize())
            .cloned()
            .unwrap_or_default()
    }

    /// Clears stored hints for an origin (e.g. on `Clear-Site-Data: "clientHints"`).
    pub fn clear_origin(&mut self, origin: &ParsedOrigin) {
        self.entries.remove(&origin.serialize());
    }
}

// ============================================================================
// SECTION 4: REFERRER POLICY, ACCEPT-LANGUAGE, AND CHROME HEADER BUILDER (G-04)
// ============================================================================

/// W3C Referrer Policy tokens controlling `Referer` header emission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReferrerPolicy {
    NoReferrer,
    NoReferrerWhenDowngrade,
    Origin,
    OriginWhenCrossOrigin,
    SameOrigin,
    StrictOrigin,
    StrictOriginWhenCrossOrigin,
    UnsafeUrl,
}

impl Default for ReferrerPolicy {
    /// Chrome's default referrer policy since Chrome 85 is `strict-origin-when-cross-origin`.
    fn default() -> Self {
        Self::StrictOriginWhenCrossOrigin
    }
}

impl ReferrerPolicy {
    /// Parses a `Referrer-Policy` token (selecting the last valid token in comma-separated lists).
    pub fn parse(header_value: &str) -> Option<Self> {
        let mut last = None;
        for part in header_value.split(',') {
            let parsed = match part.trim().to_ascii_lowercase().as_str() {
                "no-referrer" => Some(Self::NoReferrer),
                "no-referrer-when-downgrade" => Some(Self::NoReferrerWhenDowngrade),
                "origin" => Some(Self::Origin),
                "origin-when-cross-origin" => Some(Self::OriginWhenCrossOrigin),
                "same-origin" => Some(Self::SameOrigin),
                "strict-origin" => Some(Self::StrictOrigin),
                "strict-origin-when-cross-origin" => Some(Self::StrictOriginWhenCrossOrigin),
                "unsafe-url" => Some(Self::UnsafeUrl),
                _ => None,
            };
            if parsed.is_some() {
                last = parsed;
            }
        }
        last
    }

    /// Computes the `Referer` header value to send when navigating/fetching from `referrer_url` to `target`.
    pub fn compute_referer(
        self,
        referrer_url: &str,
        target: &ParsedOrigin,
    ) -> Option<String> {
        let ref_origin = ParsedOrigin::parse(referrer_url).ok()?;
        if ref_origin.opaque || !matches!(ref_origin.scheme.as_str(), "http" | "https") {
            return None;
        }
        let stripped_url = strip_url_for_referer(referrer_url);
        let origin_only = format!("{}/", ref_origin.serialize());
        let is_downgrade = ref_origin.is_secure_scheme() && !target.is_secure_scheme();
        let same_origin = ref_origin.is_same_origin(target);

        match self {
            Self::NoReferrer => None,
            Self::NoReferrerWhenDowngrade => {
                if is_downgrade { None } else { Some(stripped_url) }
            }
            Self::Origin => Some(origin_only),
            Self::OriginWhenCrossOrigin => {
                if same_origin { Some(stripped_url) } else { Some(origin_only) }
            }
            Self::SameOrigin => {
                if same_origin { Some(stripped_url) } else { None }
            }
            Self::StrictOrigin => {
                if is_downgrade { None } else { Some(origin_only) }
            }
            Self::StrictOriginWhenCrossOrigin => {
                if same_origin {
                    Some(stripped_url)
                } else if is_downgrade {
                    None
                } else {
                    Some(origin_only)
                }
            }
            Self::UnsafeUrl => Some(stripped_url),
        }
    }
}

/// Strips fragment (`#...`) and userinfo (`user:pass@`) from a URL before sending as `Referer`.
fn strip_url_for_referer(url: &str) -> String {
    let without_frag = url.split('#').next().unwrap_or(url);
    if let Some(scheme_end) = without_frag.find("://") {
        let after = &without_frag[scheme_end + 3..];
        let path_start = after.find('/').unwrap_or(after.len());
        let authority = &after[..path_start];
        if let Some(at_idx) = authority.rfind('@') {
            return format!(
                "{}{}{}",
                &without_frag[..scheme_end + 3],
                &authority[at_idx + 1..],
                &after[path_start..]
            );
        }
    }
    without_frag.to_string()
}

/// Formats an `Accept-Language` header from an ordered list of BCP-47 language tags.
///
/// Matches Chrome's quality-value assignment: first entry omits `;q=`, subsequent entries
/// decrement by `0.1` down to `0.1`.
pub fn format_accept_language(languages: &[&str]) -> String {
    if languages.is_empty() {
        return "en-US,en;q=0.9".to_string();
    }
    let mut parts = Vec::with_capacity(languages.len());
    for (idx, lang) in languages.iter().enumerate() {
        let trimmed = lang.trim();
        if trimmed.is_empty() {
            continue;
        }
        if idx == 0 {
            parts.push(trimmed.to_string());
        } else {
            let q = 9usize.saturating_sub(idx - 1).max(1);
            parts.push(format!("{trimmed};q=0.{q}"));
        }
    }
    if parts.is_empty() {
        "en-US,en;q=0.9".to_string()
    } else {
        parts.join(",")
    }
}

/// Validates that a header name and value do not contain CRLF or NUL injection characters.
pub fn validate_header_pair(name: &str, value: &str) -> Result<(), HeaderPolicyError> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'!'))
    {
        return Err(HeaderPolicyError::HeaderInjection(format!(
            "illegal header name: {name:?}"
        )));
    }
    if value
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == 0x00)
    {
        return Err(HeaderPolicyError::HeaderInjection(format!(
            "illegal control char in value for {name}"
        )));
    }
    Ok(())
}

/// Chrome-aligned HTTP request header builder supporting Client Hints, Fetch Metadata,
/// Referrer Policy, `Upgrade-Insecure-Requests`, `Accept`, `Accept-Language`,
/// `Accept-Encoding` (including `zstd`), `Origin`, and canonical Chrome header ordering.
#[derive(Debug, Clone)]
pub struct ChromeHeaderBuilder {
    profile: ClientHintsProfile,
    psl: PublicSuffixTable,
    languages: Vec<String>,
    referrer_policy: ReferrerPolicy,
    enable_zstd: bool,
    enable_priority_header: bool,
    hints_cache: ClientHintsCache,
}

impl Default for ChromeHeaderBuilder {
    fn default() -> Self {
        Self::new(ClientHintsProfile::chrome_windows(131))
    }
}

impl ChromeHeaderBuilder {
    /// Creates a new `ChromeHeaderBuilder` with the given [`ClientHintsProfile`].
    pub fn new(profile: ClientHintsProfile) -> Self {
        Self {
            profile,
            psl: PublicSuffixTable::default(),
            languages: vec!["en-US".to_string(), "en".to_string()],
            referrer_policy: ReferrerPolicy::default(),
            enable_zstd: true,
            enable_priority_header: true,
            hints_cache: ClientHintsCache::new(),
        }
    }

    /// Sets the preferred `Accept-Language` list (e.g. `&["en-US", "en", "de"]`).
    pub fn with_languages(mut self, langs: &[&str]) -> Self {
        self.languages = langs.iter().map(|s| s.to_string()).collect();
        self
    }

    /// Sets the default [`ReferrerPolicy`].
    pub fn with_referrer_policy(mut self, policy: ReferrerPolicy) -> Self {
        self.referrer_policy = policy;
        self
    }

    /// Enables or disables advertising `zstd` in `Accept-Encoding`.
    pub fn with_zstd(mut self, enabled: bool) -> Self {
        self.enable_zstd = enabled;
        self
    }

    /// Enables or disables RFC 9218 `Priority` header emission.
    pub fn with_priority_header(mut self, enabled: bool) -> Self {
        self.enable_priority_header = enabled;
        self
    }

    /// Returns a mutable reference to the per-origin [`ClientHintsCache`].
    pub fn hints_cache_mut(&mut self) -> &mut ClientHintsCache {
        &mut self.hints_cache
    }

    /// Returns a reference to the active [`PublicSuffixTable`].
    pub fn psl(&self) -> &PublicSuffixTable {
        &self.psl
    }

    /// Returns a reference to the active [`ClientHintsProfile`].
    pub fn profile(&self) -> &ClientHintsProfile {
        &self.profile
    }

    /// Builds a complete, canonically ordered Chrome request header list for a request.
    #[allow(clippy::too_many_arguments)]
    pub fn build_headers(
        &self,
        method: &str,
        target_url: &str,
        initiator_url: Option<&str>,
        dest: FetchDestination,
        mode: FetchMode,
        user_activated: bool,
        extra_headers: &[(String, String)],
    ) -> Result<Vec<(String, String)>, HeaderPolicyError> {
        let target = ParsedOrigin::parse(target_url)?;
        let initiator = match initiator_url {
            Some(u) => Some(ParsedOrigin::parse(u)?),
            None => None,
        };

        let mut fetch_meta = if dest.is_navigation() && mode == FetchMode::Navigate {
            FetchMetadata::top_level_navigation(
                initiator.as_ref(),
                &target,
                user_activated,
                &self.psl,
            )
        } else {
            FetchMetadata::subresource(dest, mode, initiator.as_ref(), &target, &self.psl)
        };
        fetch_meta.dest = dest;
        fetch_meta.mode = mode;

        let mut headers: Vec<(String, String)> = Vec::with_capacity(20);

        // 1. Client Hints (on trustworthy origins)
        let opted_in = self.hints_cache.hints_for(&target);
        headers.extend(self.profile.to_headers(&target, &opted_in));

        // 2. Upgrade-Insecure-Requests on navigation destinations
        if dest.is_navigation() {
            headers.push(("Upgrade-Insecure-Requests".to_string(), "1".to_string()));
        }

        // 3. User-Agent
        headers.push(("User-Agent".to_string(), self.profile.user_agent.clone()));

        // 4. Accept
        headers.push((
            "Accept".to_string(),
            dest.chrome_accept_header().to_string(),
        ));

        // 5. Origin (for CORS, WebSocket, or non-safe methods)
        let upper_method = method.to_ascii_uppercase();
        let needs_origin = matches!(mode, FetchMode::Cors | FetchMode::WebSocket)
            || !matches!(upper_method.as_str(), "GET" | "HEAD");
        if needs_origin {
            if let Some(ref init) = initiator {
                headers.push(("Origin".to_string(), init.serialize()));
            }
        }

        // 6. Fetch Metadata (`Sec-Fetch-*`)
        headers.extend(fetch_meta.to_headers(&target));

        // 7. Referer
        if let Some(ref_url) = initiator_url {
            if let Some(referer) = self.referrer_policy.compute_referer(ref_url, &target) {
                headers.push(("Referer".to_string(), referer));
            }
        }

        // 8. Accept-Encoding (Chrome sends `br` and `zstd` only on HTTPS/trustworthy origins)
        let accept_encoding = if target.is_potentially_trustworthy() {
            if self.enable_zstd {
                "gzip, deflate, br, zstd"
            } else {
                "gzip, deflate, br"
            }
        } else {
            "gzip, deflate"
        };
        headers.push(("Accept-Encoding".to_string(), accept_encoding.to_string()));

        // 9. Accept-Language
        let lang_refs: Vec<&str> = self.languages.iter().map(String::as_str).collect();
        headers.push((
            "Accept-Language".to_string(),
            format_accept_language(&lang_refs),
        ));

        // 10. Priority
        if self.enable_priority_header {
            headers.push((
                "Priority".to_string(),
                dest.chrome_priority_header().to_string(),
            ));
        }

        // 11. Merge caller extra headers (caller overrides generated headers case-insensitively)
        for (k, v) in extra_headers {
            validate_header_pair(k, v)?;
            if let Some(existing) = headers.iter_mut().find(|(ek, _)| ek.eq_ignore_ascii_case(k)) {
                existing.1 = v.clone();
            } else {
                headers.push((k.clone(), v.clone()));
            }
        }

        // 12. Canonical Chrome header ordering
        headers.sort_by_key(|(k, _)| chrome_header_sort_rank(k));
        Ok(headers)
    }
}

/// Returns Chrome's canonical wire-order rank for an HTTP request header name.
fn chrome_header_sort_rank(name: &str) -> u16 {
    match name.to_ascii_lowercase().as_str() {
        "host" => 10,
        "connection" => 20,
        "content-length" => 25,
        "cache-control" => 30,
        "sec-ch-ua" => 40,
        "sec-ch-ua-mobile" => 41,
        "sec-ch-ua-platform" => 42,
        "sec-ch-ua-platform-version" => 43,
        "sec-ch-ua-arch" => 44,
        "sec-ch-ua-bitness" => 45,
        "sec-ch-ua-full-version-list" => 46,
        "sec-ch-ua-model" => 47,
        "sec-ch-ua-wow64" => 48,
        "upgrade-insecure-requests" => 50,
        "origin" => 55,
        "content-type" => 58,
        "user-agent" => 60,
        "accept" => 70,
        "sec-purpose" => 75,
        "sec-fetch-site" => 80,
        "sec-fetch-mode" => 81,
        "sec-fetch-user" => 82,
        "sec-fetch-dest" => 83,
        "sec-fetch-storage-access" => 84,
        "referer" => 90,
        "accept-encoding" => 100,
        "accept-language" => 110,
        "priority" => 115,
        "cookie" => 120,
        _ => 200,
    }
}

// ============================================================================
// SECTION 5: HSTS PRELOAD & DYNAMIC STORE (RFC 6797) (G-05)
// ============================================================================

/// Parsed RFC 6797 `Strict-Transport-Security` header directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HstsDirective {
    /// `max-age` in seconds (0 means remove dynamic entry).
    pub max_age_secs: u64,
    /// Whether `includeSubDomains` was specified.
    pub include_subdomains: bool,
    /// Whether `preload` was specified.
    pub preload: bool,
}

/// Parses an RFC 6797 `Strict-Transport-Security` header value.
///
/// Returns `None` if `max-age` is missing, malformed, or duplicated.
pub fn parse_hsts_header(header_value: &str) -> Option<HstsDirective> {
    let mut max_age: Option<u64> = None;
    let mut include_subdomains = false;
    let mut preload = false;

    for raw_part in header_value.split(';') {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((k, v)) = part.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches('"');
            if key == "max-age" {
                if max_age.is_some() {
                    return None; // Duplicate max-age invalid per RFC 6797 §6.1
                }
                if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                max_age = val.parse::<u64>().ok();
            }
        } else {
            let token = part.to_ascii_lowercase();
            match token.as_str() {
                "includesubdomains" => {
                    if include_subdomains {
                        return None;
                    }
                    include_subdomains = true;
                }
                "preload" => {
                    preload = true;
                }
                _ => {}
            }
        }
    }

    Some(HstsDirective {
        max_age_secs: max_age?,
        include_subdomains,
        preload,
    })
}

/// Stored HSTS pin for a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HstsEntry {
    /// Canonical lowercase hostname.
    pub host: String,
    /// Expiration timestamp in Unix epoch seconds (`u64::MAX` for preloaded entries).
    pub expires_at_secs: u64,
    /// Applies to all subdomains of `host`.
    pub include_subdomains: bool,
    /// Whether this entry originated from the built-in Chrome HSTS preload list.
    pub preloaded: bool,
}

/// HSTS policy store combining Chrome's built-in preload domains with dynamic
/// `Strict-Transport-Security` headers observed at runtime.
#[derive(Debug, Clone)]
pub struct HstsStore {
    preloaded: HashMap<String, HstsEntry>,
    dynamic: HashMap<String, HstsEntry>,
}

impl Default for HstsStore {
    fn default() -> Self {
        Self::with_chrome_preloads()
    }
}

impl HstsStore {
    /// Creates an empty `HstsStore` without preload entries.
    pub fn empty() -> Self {
        Self {
            preloaded: HashMap::new(),
            dynamic: HashMap::new(),
        }
    }

    /// Creates an `HstsStore` pre-populated with high-profile Chrome HSTS preload domains & TLDs.
    pub fn with_chrome_preloads() -> Self {
        let mut store = Self::empty();
        for &(host, include_subdomains) in CHROME_HSTS_PRELOADS {
            store.preloaded.insert(
                host.to_string(),
                HstsEntry {
                    host: host.to_string(),
                    expires_at_secs: u64::MAX,
                    include_subdomains,
                    preloaded: true,
                },
            );
        }
        store
    }

    /// Records a dynamic `Strict-Transport-Security` header received over a valid HTTPS connection.
    pub fn apply_header(
        &mut self,
        host: &str,
        header_value: &str,
        now_secs: u64,
    ) -> Option<HstsDirective> {
        let canonical = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if canonical.is_empty()
            || is_valid_ipv4_literal(&canonical)
            || is_valid_ipv6_literal(&canonical)
        {
            return None; // RFC 6797 §8.1.1: ignore HSTS for IP literals
        }
        let directive = parse_hsts_header(header_value)?;
        if directive.max_age_secs == 0 {
            self.dynamic.remove(&canonical);
        } else {
            self.dynamic.insert(
                canonical.clone(),
                HstsEntry {
                    host: canonical,
                    expires_at_secs: now_secs.saturating_add(directive.max_age_secs),
                    include_subdomains: directive.include_subdomains,
                    preloaded: false,
                },
            );
        }
        Some(directive)
    }

    /// Returns the matching active [`HstsEntry`] for `host` at `now_secs`, walking parent labels
    /// for `includeSubDomains` matches. Dynamic entries take precedence over preloaded entries.
    pub fn lookup(&self, host: &str, now_secs: u64) -> Option<&HstsEntry> {
        let canonical = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if canonical.is_empty()
            || is_valid_ipv4_literal(&canonical)
            || is_valid_ipv6_literal(&canonical)
        {
            return None;
        }
        let labels: Vec<&str> = canonical.split('.').collect();
        for start in 0..labels.len() {
            let candidate = labels[start..].join(".");
            let is_subdomain = start > 0;
            if let Some(entry) = self.dynamic.get(&candidate) {
                if entry.expires_at_secs > now_secs && (!is_subdomain || entry.include_subdomains) {
                    return Some(entry);
                }
            }
            if let Some(entry) = self.preloaded.get(&candidate) {
                if !is_subdomain || entry.include_subdomains {
                    return Some(entry);
                }
            }
        }
        None
    }

    /// Returns true if `host` must be upgraded to HTTPS at `now_secs`.
    pub fn should_upgrade(&self, host: &str, now_secs: u64) -> bool {
        self.lookup(host, now_secs).is_some()
    }

    /// Removes expired dynamic entries.
    pub fn purge_expired(&mut self, now_secs: u64) -> usize {
        let before = self.dynamic.len();
        self.dynamic.retain(|_, e| e.expires_at_secs > now_secs);
        before - self.dynamic.len()
    }

    /// Returns the count of dynamic HSTS entries currently stored.
    pub fn dynamic_len(&self) -> usize {
        self.dynamic.len()
    }
}

/// Curated subset of Chromium's `transport_security_state_static.json` preload list.
const CHROME_HSTS_PRELOADS: &[(&str, bool)] = &[
    // HSTS-preloaded gTLDs
    ("dev", true),
    ("app", true),
    ("page", true),
    ("new", true),
    ("how", true),
    ("soy", true),
    ("foo", true),
    ("chrome", true),
    ("google", true),
    // High-profile preloaded domains
    ("google.com", false),
    ("accounts.google.com", true),
    ("mail.google.com", true),
    ("gmail.com", true),
    ("youtube.com", true),
    ("chromium.org", true),
    ("github.com", true),
    ("github.io", true),
    ("mozilla.org", true),
    ("cloudflare.com", true),
    ("wikipedia.org", true),
    ("paypal.com", true),
    ("stripe.com", true),
    ("apple.com", false),
    ("icloud.com", true),
    ("facebook.com", true),
    ("twitter.com", true),
    ("x.com", true),
    ("linkedin.com", true),
    ("dropbox.com", true),
    ("1password.com", true),
    ("bitwarden.com", true),
    ("signal.org", true),
    ("proton.me", true),
    ("fastmail.com", true),
    ("letsencrypt.org", true),
];

// ============================================================================
// SECTION 6: MIXED-CONTENT AUTO-UPGRADE & BLOCKING POLICY (G-06)
// ============================================================================

/// W3C Mixed Content Level 2 resource category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MixedContentCategory {
    /// Passive / optionally-blockable media (`img`, `audio`, `video`) that Chrome auto-upgrades.
    Upgradeable,
    /// Active / blockable content (`script`, `iframe`, `style`, `fetch`, `ws`, `font`, etc.).
    Blockable,
    /// Top-level navigation (not subject to mixed-content subresource blocking).
    Exempt,
}

/// Reason why a mixed-content decision was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MixedContentReason {
    /// Request target is already potentially trustworthy (`https:`, `wss:`, `localhost`, etc.).
    AlreadyTrustworthy,
    /// Embedding document is not a secure context.
    InsecureEmbedder,
    /// Host matched an active HSTS preload or dynamic pin.
    HstsUpgrade { preloaded: bool },
    /// CSP `upgrade-insecure-requests` directive triggered upgrade.
    CspUpgradeInsecureRequests,
    /// Passive media (`img`/`audio`/`video`) auto-upgraded per Chrome Mixed Content Level 2.
    PassiveAutoUpgrade,
    /// Active mixed content blocked on HTTPS page.
    ActiveMixedContentBlocked,
    /// Passive content blocked because CSP `block-all-mixed-content` or strict mode is active.
    BlockAllMixedContent,
    /// Top-level navigation allowed (or upgraded via HTTPS-First mode).
    TopLevelNavigation,
}

/// Outcome of evaluating a subresource request against [`MixedContentPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MixedContentDecision {
    /// Allow the request unchanged.
    Allow {
        reason: MixedContentReason,
    },
    /// Auto-upgrade the request URL from `http://` -> `https://` or `ws://` -> `wss://`.
    Upgrade {
        upgraded_url: String,
        category: MixedContentCategory,
        reason: MixedContentReason,
    },
    /// Block the request completely.
    Block {
        category: MixedContentCategory,
        reason: MixedContentReason,
    },
}

impl MixedContentDecision {
    /// Returns true if the request is blocked.
    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Block { .. })
    }

    /// Returns the upgraded URL if this decision upgraded the request.
    pub fn upgraded_url(&self) -> Option<&str> {
        match self {
            Self::Upgrade { upgraded_url, .. } => Some(upgraded_url.as_str()),
            _ => None,
        }
    }
}

/// Audit record emitted by [`MixedContentPolicy`] for security UI / DevTools reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MixedContentAuditEntry {
    /// Document origin that initiated the request.
    pub document_origin: String,
    /// Original requested URL.
    pub requested_url: String,
    /// Fetch destination.
    pub destination: FetchDestination,
    /// Resulting policy decision.
    pub decision: MixedContentDecision,
}

/// Chrome-aligned W3C Mixed Content Level 2 policy engine with HSTS integration.
#[derive(Debug, Clone)]
pub struct MixedContentPolicy {
    /// Enable automatic `http://` -> `https://` upgrade for passive media (`img`/`audio`/`video`).
    pub auto_upgrade_passive: bool,
    /// Enforce CSP `upgrade-insecure-requests` for all insecure subresources.
    pub csp_upgrade_insecure_requests: bool,
    /// Enforce CSP `block-all-mixed-content` (blocks even passive media without upgrading).
    pub block_all_mixed_content: bool,
    /// Enable HTTPS-First mode for top-level `http://` navigations.
    pub https_first_mode: bool,
    /// HSTS store for HSTS-aware upgrades.
    pub hsts: HstsStore,
    /// Recorded audit events.
    audit_log: Vec<MixedContentAuditEntry>,
}

impl Default for MixedContentPolicy {
    fn default() -> Self {
        Self {
            auto_upgrade_passive: true,
            csp_upgrade_insecure_requests: false,
            block_all_mixed_content: false,
            https_first_mode: false,
            hsts: HstsStore::with_chrome_preloads(),
            audit_log: Vec::new(),
        }
    }
}

impl MixedContentPolicy {
    /// Creates a new `MixedContentPolicy` with Chrome defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Classifies a [`FetchDestination`] into `Upgradeable`, `Blockable`, or `Exempt`.
    pub fn categorize(dest: FetchDestination) -> MixedContentCategory {
        match dest {
            FetchDestination::Document => MixedContentCategory::Exempt,
            FetchDestination::Image | FetchDestination::Audio | FetchDestination::Video => {
                MixedContentCategory::Upgradeable
            }
            _ => MixedContentCategory::Blockable,
        }
    }

    /// Rewrites an `http://` URL to `https://` or `ws://` to `wss://`, stripping default port `:80`.
    pub fn upgrade_url_scheme(url: &str) -> Option<String> {
        let trimmed = url.trim();
        let (new_scheme, rest) = if let Some(r) = trimmed.strip_prefix("http://") {
            ("https://", r)
        } else if let Some(r) = trimmed.strip_prefix("HTTP://") {
            ("https://", r)
        } else if let Some(r) = trimmed.strip_prefix("ws://") {
            ("wss://", r)
        } else if let Some(r) = trimmed.strip_prefix("WS://") {
            ("wss://", r)
        } else {
            return None;
        };

        // Strip explicit `:80` if present on authority so `https://host:80/` becomes `https://host/`.
        let path_start = rest.find(|c| matches!(c, '/' | '?' | '#')).unwrap_or(rest.len());
        let authority = &rest[..path_start];
        let suffix = &rest[path_start..];
        let cleaned_authority = authority.strip_suffix(":80").unwrap_or(authority);
        Some(format!("{new_scheme}{cleaned_authority}{suffix}"))
    }

    /// Evaluates a request from `document_url` to `target_url` for `dest` at timestamp `now_secs`.
    pub fn evaluate(
        &mut self,
        document_url: &str,
        target_url: &str,
        dest: FetchDestination,
        now_secs: u64,
    ) -> MixedContentDecision {
        let decision = self.evaluate_readonly(document_url, target_url, dest, now_secs);
        self.audit_log.push(MixedContentAuditEntry {
            document_origin: document_url.to_string(),
            requested_url: target_url.to_string(),
            destination: dest,
            decision: decision.clone(),
        });
        decision
    }

    /// Evaluates mixed-content and HSTS upgrade rules without mutating the audit log.
    pub fn evaluate_readonly(
        &self,
        document_url: &str,
        target_url: &str,
        dest: FetchDestination,
        now_secs: u64,
    ) -> MixedContentDecision {
        let Ok(target_origin) = ParsedOrigin::parse(target_url) else {
            return MixedContentDecision::Block {
                category: Self::categorize(dest),
                reason: MixedContentReason::ActiveMixedContentBlocked,
            };
        };

        // 1. Potentially trustworthy targets (`https:`, `wss:`, `localhost`, `127.0.0.1`, `[::1]`) are never mixed content.
        if target_origin.is_potentially_trustworthy() {
            return MixedContentDecision::Allow {
                reason: MixedContentReason::AlreadyTrustworthy,
            };
        }

        let category = Self::categorize(dest);

        // 2. HSTS upgrade applies before mixed-content blocking for any `http:`/`ws:` request to an HSTS host.
        if let Some(entry) = self.hsts.lookup(&target_origin.host, now_secs) {
            if let Some(upgraded_url) = Self::upgrade_url_scheme(target_url) {
                return MixedContentDecision::Upgrade {
                    upgraded_url,
                    category,
                    reason: MixedContentReason::HstsUpgrade {
                        preloaded: entry.preloaded,
                    },
                };
            }
        }

        // 3. Top-level document navigation
        if category == MixedContentCategory::Exempt {
            if self.https_first_mode {
                if let Some(upgraded_url) = Self::upgrade_url_scheme(target_url) {
                    return MixedContentDecision::Upgrade {
                        upgraded_url,
                        category,
                        reason: MixedContentReason::TopLevelNavigation,
                    };
                }
            }
            return MixedContentDecision::Allow {
                reason: MixedContentReason::TopLevelNavigation,
            };
        }

        // 4. Check if embedding document is a secure context
        let doc_trustworthy = ParsedOrigin::parse(document_url)
            .map(|o| o.is_potentially_trustworthy())
            .unwrap_or(false);
        if !doc_trustworthy {
            return MixedContentDecision::Allow {
                reason: MixedContentReason::InsecureEmbedder,
            };
        }

        // 5. CSP `upgrade-insecure-requests` upgrades all subresources on HTTPS pages
        if self.csp_upgrade_insecure_requests {
            if let Some(upgraded_url) = Self::upgrade_url_scheme(target_url) {
                return MixedContentDecision::Upgrade {
                    upgraded_url,
                    category,
                    reason: MixedContentReason::CspUpgradeInsecureRequests,
                };
            }
        }

        // 6. CSP `block-all-mixed-content` blocks both passive and active mixed content
        if self.block_all_mixed_content {
            return MixedContentDecision::Block {
                category,
                reason: MixedContentReason::BlockAllMixedContent,
            };
        }

        // 7. Mixed Content Level 2: passive media auto-upgrades; active content blocks.
        match category {
            MixedContentCategory::Upgradeable => {
                if self.auto_upgrade_passive {
                    if let Some(upgraded_url) = Self::upgrade_url_scheme(target_url) {
                        return MixedContentDecision::Upgrade {
                            upgraded_url,
                            category,
                            reason: MixedContentReason::PassiveAutoUpgrade,
                        };
                    }
                }
                MixedContentDecision::Block {
                    category,
                    reason: MixedContentReason::BlockAllMixedContent,
                }
            }
            MixedContentCategory::Blockable => MixedContentDecision::Block {
                category,
                reason: MixedContentReason::ActiveMixedContentBlocked,
            },
            MixedContentCategory::Exempt => MixedContentDecision::Allow {
                reason: MixedContentReason::TopLevelNavigation,
            },
        }
    }

    /// Returns the recorded mixed-content audit trail.
    pub fn audit_log(&self) -> &[MixedContentAuditEntry] {
        &self.audit_log
    }
}

// ============================================================================
// SECTION 7: STRICT TLS SECURITY AUDIT (G-07)
// ============================================================================

/// Negotiated TLS protocol version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TlsVersion {
    Ssl30,
    Tls10,
    Tls11,
    Tls12,
    Tls13,
}

impl TlsVersion {
    /// Returns the human-readable protocol name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ssl30 => "SSL 3.0",
            Self::Tls10 => "TLS 1.0",
            Self::Tls11 => "TLS 1.1",
            Self::Tls12 => "TLS 1.2",
            Self::Tls13 => "TLS 1.3",
        }
    }
}

/// Key exchange group negotiated during TLS handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyExchangeGroup {
    RsaStatic,
    Ffdhe2048,
    Secp256r1,
    Secp384r1,
    X25519,
    X25519MlKem768,
}

impl KeyExchangeGroup {
    /// Returns true if this group provides Forward Secrecy (ECDHE/DHE/Hybrid PQ).
    pub fn has_forward_secrecy(self) -> bool {
        !matches!(self, Self::RsaStatic)
    }

    /// Returns true if this group includes post-quantum hybrid key agreement.
    pub fn is_post_quantum_hybrid(self) -> bool {
        matches!(self, Self::X25519MlKem768)
    }
}

/// Signature algorithm used on a certificate in the chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CertSignatureAlg {
    Md5WithRsa,
    Sha1WithRsa,
    Sha256WithRsa,
    Sha384WithRsa,
    RsaPssSha256,
    EcdsaSha256,
    EcdsaSha384,
    Ed25519,
}

impl CertSignatureAlg {
    /// Returns true if this signature algorithm is cryptographically broken/deprecated.
    pub fn is_deprecated(self) -> bool {
        matches!(self, Self::Md5WithRsa | Self::Sha1WithRsa)
    }
}

/// Leaf certificate metadata evaluated during a TLS security audit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeafCertInfo {
    /// Subject Alternative Name DNS entries (e.g. `["example.com", "*.example.com"]`).
    pub san_dns_names: Vec<String>,
    /// Validity start in Unix epoch seconds.
    pub not_before_secs: u64,
    /// Validity end in Unix epoch seconds.
    pub not_after_secs: u64,
    /// Public key algorithm and size in bits (e.g. `("RSA", 2048)` or `("ECDSA", 256)`).
    pub key_algorithm: String,
    pub key_bits: u16,
    /// Signature algorithm used by the issuer.
    pub signature_alg: CertSignatureAlg,
    /// Whether the chain terminates at a trusted root CA.
    pub trusted_root: bool,
    /// Whether the certificate is self-signed.
    pub self_signed: bool,
}

impl LeafCertInfo {
    /// Returns the total certificate validity lifetime in days.
    pub fn lifetime_days(&self) -> u64 {
        self.not_after_secs.saturating_sub(self.not_before_secs) / 86_400
    }
}

/// Input parameters describing an established TLS connection for [`TlsSecurityAudit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsConnectionInfo {
    /// Target hostname requested via SNI.
    pub hostname: String,
    /// Negotiated TLS version.
    pub version: TlsVersion,
    /// IANA cipher suite name (e.g. `"TLS_AES_128_GCM_SHA256"`).
    pub cipher_suite: String,
    /// Negotiated key exchange group.
    pub key_exchange: KeyExchangeGroup,
    /// Leaf certificate metadata.
    pub leaf_cert: LeafCertInfo,
    /// Optional OCSP stapling status (`true` = Good stapled response present).
    pub ocsp_stapled_good: bool,
    /// Whether ALPN negotiated HTTP/2 or HTTP/3.
    pub alpn_protocol: Option<String>,
}

/// Severity of an individual TLS audit finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TlsFindingSeverity {
    Info,
    Warning,
    Error,
    Critical,
}

/// Individual diagnostic finding produced by [`TlsSecurityAudit::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsFinding {
    /// Short machine-readable code (e.g. `"TLS_VERSION_DEPRECATED"`).
    pub code: &'static str,
    /// Finding severity.
    pub severity: TlsFindingSeverity,
    /// Human-readable explanation.
    pub message: String,
}

/// Overall TLS security grading aligned with Chrome's Security Panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TlsSecurityLevel {
    Insecure,
    Deprecated,
    SecureWithWarnings,
    Secure,
}

/// Result of auditing a TLS connection against Chrome's modern TLS security baseline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsSecurityAudit {
    /// Overall security level.
    pub level: TlsSecurityLevel,
    /// Numeric hygiene score (`0..=100`).
    pub score: u8,
    /// Whether the connection passes Chrome's minimum security bar (no `Error`/`Critical` findings).
    pub acceptable: bool,
    /// Detailed findings.
    pub findings: Vec<TlsFinding>,
}

/// Maximum leaf certificate lifetime enforced by Chrome (398 days per CA/Browser Forum).
pub const CHROME_MAX_CERT_LIFETIME_DAYS: u64 = 398;

impl TlsSecurityAudit {
    /// Evaluates `conn` at Unix timestamp `now_secs` against Chrome's strict TLS policy.
    pub fn evaluate(conn: &TlsConnectionInfo, now_secs: u64) -> Self {
        let mut findings = Vec::new();
        let mut score: i32 = 100;

        // 1. Protocol version check
        match conn.version {
            TlsVersion::Ssl30 | TlsVersion::Tls10 | TlsVersion::Tls11 => {
                score -= 60;
                findings.push(TlsFinding {
                    code: "TLS_VERSION_OBSOLETE",
                    severity: TlsFindingSeverity::Critical,
                    message: format!("{} is obsolete and rejected by Chrome", conn.version.as_str()),
                });
            }
            TlsVersion::Tls12 => {
                score -= 5;
                findings.push(TlsFinding {
                    code: "TLS_12_PREFER_13",
                    severity: TlsFindingSeverity::Info,
                    message: "TLS 1.2 negotiated; TLS 1.3 is preferred".to_string(),
                });
            }
            TlsVersion::Tls13 => {}
        }

        // 2. Cipher suite hygiene
        let upper_cipher = conn.cipher_suite.to_ascii_uppercase();
        if upper_cipher.contains("NULL")
            || upper_cipher.contains("EXPORT")
            || upper_cipher.contains("RC4")
            || upper_cipher.contains("3DES")
            || upper_cipher.contains("DES_CBC")
            || upper_cipher.contains("MD5")
        {
            score -= 50;
            findings.push(TlsFinding {
                code: "TLS_CIPHER_BROKEN",
                severity: TlsFindingSeverity::Critical,
                message: format!("broken cipher suite negotiated: {}", conn.cipher_suite),
            });
        } else if upper_cipher.contains("CBC") {
            score -= 20;
            findings.push(TlsFinding {
                code: "TLS_CIPHER_NON_AEAD",
                severity: TlsFindingSeverity::Warning,
                message: format!("non-AEAD CBC cipher suite negotiated: {}", conn.cipher_suite),
            });
        }

        // 3. Key exchange / Forward Secrecy
        if !conn.key_exchange.has_forward_secrecy() {
            score -= 35;
            findings.push(TlsFinding {
                code: "TLS_NO_FORWARD_SECRECY",
                severity: TlsFindingSeverity::Error,
                message: "key exchange lacks Perfect Forward Secrecy (ECDHE/DHE)".to_string(),
            });
        } else if conn.key_exchange.is_post_quantum_hybrid() {
            findings.push(TlsFinding {
                code: "TLS_PQ_HYBRID_ACTIVE",
                severity: TlsFindingSeverity::Info,
                message: "post-quantum hybrid key exchange (X25519MLKEM768) active".to_string(),
            });
        }

        // 4. Certificate trust & validity window
        let cert = &conn.leaf_cert;
        if cert.self_signed || !cert.trusted_root {
            score -= 60;
            findings.push(TlsFinding {
                code: "CERT_UNTRUSTED_ROOT",
                severity: TlsFindingSeverity::Critical,
                message: "certificate does not chain to a trusted root CA".to_string(),
            });
        }
        if now_secs < cert.not_before_secs {
            score -= 50;
            findings.push(TlsFinding {
                code: "CERT_NOT_YET_VALID",
                severity: TlsFindingSeverity::Critical,
                message: "certificate validity period has not started yet".to_string(),
            });
        }
        if now_secs > cert.not_after_secs {
            score -= 50;
            findings.push(TlsFinding {
                code: "CERT_EXPIRED",
                severity: TlsFindingSeverity::Critical,
                message: "certificate has expired".to_string(),
            });
        }
        let lifetime_days = cert.lifetime_days();
        if lifetime_days > CHROME_MAX_CERT_LIFETIME_DAYS {
            score -= 30;
            findings.push(TlsFinding {
                code: "CERT_VALIDITY_TOO_LONG",
                severity: TlsFindingSeverity::Error,
                message: format!(
                    "certificate lifetime ({lifetime_days} days) exceeds Chrome limit ({CHROME_MAX_CERT_LIFETIME_DAYS} days)"
                ),
            });
        }

        // 5. Signature algorithm & key strength
        if cert.signature_alg.is_deprecated() {
            score -= 50;
            findings.push(TlsFinding {
                code: "CERT_SIGNATURE_WEAK",
                severity: TlsFindingSeverity::Critical,
                message: "certificate uses deprecated MD5/SHA-1 signature algorithm".to_string(),
            });
        }
        let key_alg_upper = cert.key_algorithm.to_ascii_uppercase();
        if key_alg_upper == "RSA" && cert.key_bits < 2048 {
            score -= 45;
            findings.push(TlsFinding {
                code: "CERT_RSA_KEY_TOO_SMALL",
                severity: TlsFindingSeverity::Critical,
                message: format!("RSA key size {} bits is below 2048-bit minimum", cert.key_bits),
            });
        } else if key_alg_upper == "ECDSA" && cert.key_bits < 256 {
            score -= 45;
            findings.push(TlsFinding {
                code: "CERT_ECDSA_KEY_TOO_SMALL",
                severity: TlsFindingSeverity::Critical,
                message: format!("ECDSA key size {} bits is below P-256 minimum", cert.key_bits),
            });
        }

        // 6. SAN hostname matching (RFC 6125)
        if !cert
            .san_dns_names
            .iter()
            .any(|san| rfc6125_hostname_matches(san, &conn.hostname))
        {
            score -= 55;
            findings.push(TlsFinding {
                code: "CERT_HOSTNAME_MISMATCH",
                severity: TlsFindingSeverity::Critical,
                message: format!(
                    "hostname {:?} does not match any SAN DNS entry",
                    conn.hostname
                ),
            });
        }

        let has_critical = findings
            .iter()
            .any(|f| f.severity == TlsFindingSeverity::Critical);
        let has_error = findings
            .iter()
            .any(|f| f.severity == TlsFindingSeverity::Error);
        let has_warning = findings
            .iter()
            .any(|f| f.severity == TlsFindingSeverity::Warning);

        let level = if has_critical {
            TlsSecurityLevel::Insecure
        } else if has_error {
            TlsSecurityLevel::Deprecated
        } else if has_warning {
            TlsSecurityLevel::SecureWithWarnings
        } else {
            TlsSecurityLevel::Secure
        };

        Self {
            level,
            score: score.clamp(0, 100) as u8,
            acceptable: !has_critical && !has_error,
            findings,
        }
    }
}

/// RFC 6125 DNS-ID hostname matching supporting a single leftmost wildcard label (`*.example.com`).
pub fn rfc6125_hostname_matches(pattern: &str, hostname: &str) -> bool {
    let pat = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    let host = hostname.trim().trim_end_matches('.').to_ascii_lowercase();
    if pat.is_empty() || host.is_empty() {
        return false;
    }
    if pat == host {
        return true;
    }
    if let Some(rest) = pat.strip_prefix("*.") {
        // Must have at least two labels after `*.` (reject `*.com`) and match exactly one label.
        if !rest.contains('.') {
            return false;
        }
        if let Some(dot_pos) = host.find('.') {
            let leftmost = &host[..dot_pos];
            let host_rest = &host[dot_pos + 1..];
            return !leftmost.is_empty() && !leftmost.contains('.') && host_rest == rest;
        }
    }
    false
}

// ============================================================================
// SECTION 8: CERTIFICATE TRANSPARENCY (RFC 6962) & CHROME CT POLICY (G-08)
// ============================================================================

/// Pure-Rust FIPS 180-4 SHA-256 hash function used for RFC 6962 CT Log IDs,
/// signed-entry reconstruction, and Merkle audit path verification.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(((data.len() + 9 + 63) / 64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.chunks_exact(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Verifies an RFC 6962 §2.1.1 Merkle Tree Audit Path (inclusion proof) for `leaf_data`.
pub fn verify_merkle_audit_path(
    leaf_data: &[u8],
    leaf_index: u64,
    tree_size: u64,
    audit_path: &[[u8; 32]],
    expected_root: &[u8; 32],
) -> bool {
    if tree_size == 0 || leaf_index >= tree_size {
        return false;
    }
    // Leaf hash: SHA-256(0x00 || leaf_data)
    let mut leaf_buf = Vec::with_capacity(1 + leaf_data.len());
    leaf_buf.push(0x00);
    leaf_buf.extend_from_slice(leaf_data);
    let mut hash = sha256(&leaf_buf);

    let mut fn_idx = leaf_index;
    let mut sn_idx = tree_size - 1;
    let mut node_buf = [0u8; 65];
    node_buf[0] = 0x01;

    for sibling in audit_path {
        if sn_idx == 0 {
            return false;
        }
        if (fn_idx & 1) == 1 || fn_idx == sn_idx {
            node_buf[1..33].copy_from_slice(sibling);
            node_buf[33..65].copy_from_slice(&hash);
            hash = sha256(&node_buf);
            while (fn_idx & 1) == 0 && fn_idx != 0 {
                fn_idx >>= 1;
                sn_idx >>= 1;
            }
        } else {
            node_buf[1..33].copy_from_slice(&hash);
            node_buf[33..65].copy_from_slice(sibling);
            hash = sha256(&node_buf);
        }
        fn_idx >>= 1;
        sn_idx >>= 1;
    }

    sn_idx == 0 && &hash == expected_root
}

/// Delivery mechanism of a Signed Certificate Timestamp (SCT).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SctOrigin {
    /// Embedded in X.509v3 certificate extension `1.3.6.1.4.1.11129.2.4.2`.
    EmbeddedInCert,
    /// Delivered via TLS `signed_certificate_timestamp` extension (type 18).
    TlsExtension,
    /// Delivered via OCSP stapled response extension.
    OcspStapled,
}

/// RFC 5246 / RFC 6962 HashAlgorithm byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SctHashAlgorithm {
    None,
    Md5,
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
    Unknown(u8),
}

impl SctHashAlgorithm {
    /// Converts a wire byte into `SctHashAlgorithm`.
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::None,
            1 => Self::Md5,
            2 => Self::Sha1,
            3 => Self::Sha224,
            4 => Self::Sha256,
            5 => Self::Sha384,
            6 => Self::Sha512,
            other => Self::Unknown(other),
        }
    }

    /// Converts `SctHashAlgorithm` into its RFC 5246 wire byte.
    pub fn to_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Md5 => 1,
            Self::Sha1 => 2,
            Self::Sha224 => 3,
            Self::Sha256 => 4,
            Self::Sha384 => 5,
            Self::Sha512 => 6,
            Self::Unknown(v) => v,
        }
    }
}

/// RFC 5246 / RFC 6962 SignatureAlgorithm byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SctSignatureAlgorithm {
    Anonymous,
    Rsa,
    Dsa,
    Ecdsa,
    Unknown(u8),
}

impl SctSignatureAlgorithm {
    /// Converts a wire byte into `SctSignatureAlgorithm`.
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Anonymous,
            1 => Self::Rsa,
            2 => Self::Dsa,
            3 => Self::Ecdsa,
            other => Self::Unknown(other),
        }
    }

    /// Converts `SctSignatureAlgorithm` into its RFC 5246 wire byte.
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Anonymous => 0,
            Self::Rsa => 1,
            Self::Dsa => 2,
            Self::Ecdsa => 3,
            Self::Unknown(v) => v,
        }
    }
}

/// Error returned when parsing a binary RFC 6962 SCT or SCT list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SctParseError {
    /// Input ended before the expected field length.
    Truncated(&'static str),
    /// SCT version byte was not `0` (v1).
    UnsupportedVersion(u8),
    /// Outer or per-SCT length prefix mismatched remaining bytes.
    LengthMismatch { expected: usize, actual: usize },
    /// Signature payload was empty.
    EmptySignature,
    /// Trailing unconsumed bytes remained after parsing.
    TrailingBytes(usize),
}

impl fmt::Display for SctParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated(field) => write!(f, "truncated SCT while reading {field}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported SCT version {v}"),
            Self::LengthMismatch { expected, actual } => {
                write!(f, "SCT length mismatch: expected {expected}, got {actual}")
            }
            Self::EmptySignature => write!(f, "SCT signature is empty"),
            Self::TrailingBytes(n) => write!(f, "{n} trailing bytes in SCT payload"),
        }
    }
}

impl std::error::Error for SctParseError {}

/// Parsed RFC 6962 §3.2 `SignedCertificateTimestamp` (version 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SctRecord {
    /// SCT version (must be `0` for RFC 6962 v1).
    pub version: u8,
    /// 32-byte CT Log ID (`SHA-256(SubjectPublicKeyInfo)`).
    pub log_id: [u8; 32],
    /// Issuance timestamp in milliseconds since Unix epoch.
    pub timestamp_ms: u64,
    /// Opaque CT extensions bytes.
    pub extensions: Vec<u8>,
    /// Signature hash algorithm (typically `Sha256`).
    pub hash_alg: SctHashAlgorithm,
    /// Signature algorithm (typically `Ecdsa` or `Rsa`).
    pub sig_alg: SctSignatureAlgorithm,
    /// Raw signature bytes.
    pub signature: Vec<u8>,
    /// Delivery mechanism (`EmbeddedInCert`, `TlsExtension`, or `OcspStapled`).
    pub origin: SctOrigin,
}

impl SctRecord {
    /// Parses a single serialized RFC 6962 v1 `SignedCertificateTimestamp`.
    pub fn parse_v1(bytes: &[u8], origin: SctOrigin) -> Result<Self, SctParseError> {
        // Minimum v1 SCT: 1 (ver) + 32 (log_id) + 8 (ts) + 2 (ext_len) + 2 (alg) + 2 (sig_len) = 47 bytes
        if bytes.len() < 47 {
            return Err(SctParseError::Truncated("sct_header"));
        }
        let version = bytes[0];
        if version != 0 {
            return Err(SctParseError::UnsupportedVersion(version));
        }
        let mut log_id = [0u8; 32];
        log_id.copy_from_slice(&bytes[1..33]);
        let timestamp_ms = u64::from_be_bytes([
            bytes[33], bytes[34], bytes[35], bytes[36], bytes[37], bytes[38], bytes[39], bytes[40],
        ]);
        let ext_len = u16::from_be_bytes([bytes[41], bytes[42]]) as usize;
        let ext_end = 43usize
            .checked_add(ext_len)
            .ok_or(SctParseError::Truncated("extensions"))?;
        if bytes.len() < ext_end + 4 {
            return Err(SctParseError::Truncated("extensions_or_sig_header"));
        }
        let extensions = bytes[43..ext_end].to_vec();
        let hash_alg = SctHashAlgorithm::from_u8(bytes[ext_end]);
        let sig_alg = SctSignatureAlgorithm::from_u8(bytes[ext_end + 1]);
        let sig_len = u16::from_be_bytes([bytes[ext_end + 2], bytes[ext_end + 3]]) as usize;
        if sig_len == 0 {
            return Err(SctParseError::EmptySignature);
        }
        let sig_start = ext_end + 4;
        let sig_end = sig_start
            .checked_add(sig_len)
            .ok_or(SctParseError::Truncated("signature"))?;
        if bytes.len() < sig_end {
            return Err(SctParseError::Truncated("signature"));
        }
        if bytes.len() > sig_end {
            return Err(SctParseError::TrailingBytes(bytes.len() - sig_end));
        }
        let signature = bytes[sig_start..sig_end].to_vec();

        Ok(Self {
            version,
            log_id,
            timestamp_ms,
            extensions,
            hash_alg,
            sig_alg,
            signature,
            origin,
        })
    }

    /// Serializes this SCT into RFC 6962 v1 binary wire format.
    pub fn encode_v1(&self) -> Vec<u8> {
        let total = 1 + 32 + 8 + 2 + self.extensions.len() + 2 + 2 + self.signature.len();
        let mut out = Vec::with_capacity(total);
        out.push(self.version);
        out.extend_from_slice(&self.log_id);
        out.extend_from_slice(&self.timestamp_ms.to_be_bytes());
        out.extend_from_slice(&(self.extensions.len() as u16).to_be_bytes());
        out.extend_from_slice(&self.extensions);
        out.push(self.hash_alg.to_u8());
        out.push(self.sig_alg.to_u8());
        out.extend_from_slice(&(self.signature.len() as u16).to_be_bytes());
        out.extend_from_slice(&self.signature);
        out
    }

    /// Constructs the RFC 6962 §3.2 `digitally-signed` payload for an `x509_entry` (type 0).
    pub fn build_x509_signed_payload(&self, der_cert: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + 1 + 8 + 2 + 3 + der_cert.len() + 2 + self.extensions.len());
        out.push(self.version); // sct_version = v1 (0)
        out.push(0x00); // signature_type = certificate_timestamp (0)
        out.extend_from_slice(&self.timestamp_ms.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes()); // entry_type = x509_entry (0)
        // 3-byte big-endian length of ASN.1Cert
        let len = der_cert.len();
        out.push(((len >> 16) & 0xFF) as u8);
        out.push(((len >> 8) & 0xFF) as u8);
        out.push((len & 0xFF) as u8);
        out.extend_from_slice(der_cert);
        out.extend_from_slice(&(self.extensions.len() as u16).to_be_bytes());
        out.extend_from_slice(&self.extensions);
        out
    }
}

/// Parses an RFC 6962 §3.3 `SignedCertificateTimestampList` (2-byte outer length + 2-byte per-SCT lengths).
pub fn parse_sct_list(bytes: &[u8], origin: SctOrigin) -> Result<Vec<SctRecord>, SctParseError> {
    if bytes.len() < 2 {
        return Err(SctParseError::Truncated("sct_list_length"));
    }
    let list_len = u16::from_be_bytes([bytes[0], bytes[1]]) as usize;
    if bytes.len() != list_len + 2 {
        return Err(SctParseError::LengthMismatch {
            expected: list_len + 2,
            actual: bytes.len(),
        });
    }
    let mut pos = 2usize;
    let mut records = Vec::new();
    while pos < bytes.len() {
        if pos + 2 > bytes.len() {
            return Err(SctParseError::Truncated("sct_item_length"));
        }
        let item_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        pos += 2;
        if pos + item_len > bytes.len() {
            return Err(SctParseError::Truncated("sct_item_body"));
        }
        let rec = SctRecord::parse_v1(&bytes[pos..pos + item_len], origin)?;
        records.push(rec);
        pos += item_len;
    }
    Ok(records)
}

/// Serializes a slice of [`SctRecord`]s into an RFC 6962 `SignedCertificateTimestampList`.
pub fn encode_sct_list(records: &[SctRecord]) -> Vec<u8> {
    let mut body = Vec::new();
    for rec in records {
        let encoded = rec.encode_v1();
        body.extend_from_slice(&(encoded.len() as u16).to_be_bytes());
        body.extend_from_slice(&encoded);
    }
    let mut out = Vec::with_capacity(2 + body.len());
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

/// Lifecycle state of a CT log in Chrome's CT log list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CtLogState {
    /// Actively accepting submissions and trusted for new SCTs.
    Usable,
    /// Frozen log; existing SCTs remain valid.
    ReadOnly,
    /// Retired at `retired_at_ms`; only SCTs issued strictly before retirement are accepted.
    Retired { retired_at_ms: u64 },
    /// Disqualified / rejected log; SCTs are never accepted.
    Rejected,
}

/// Metadata for a single recognized Certificate Transparency log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtLogInfo {
    /// Human-readable log description (e.g. `"Google 'Argon2026h1' log"`).
    pub description: String,
    /// Distinct CT log operator name (e.g. `"Google"`, `"Cloudflare"`, `"DigiCert"`, `"Let's Encrypt"`).
    pub operator: String,
    /// 32-byte Log ID (`SHA-256(SPKI)`).
    pub log_id: [u8; 32],
    /// Current Chrome log state.
    pub state: CtLogState,
}

/// Failure reason when a certificate's SCTs do not satisfy Chrome's CT policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CtPolicyFailure {
    /// Fewer valid SCTs than required for the certificate lifetime / delivery method.
    InsufficientValidScts { required: usize, actual: usize },
    /// Valid SCTs did not come from at least 2 distinct CT log operators.
    InsufficientOperatorDiversity { required_operators: usize, actual_operators: usize },
    /// No SCT came from a currently `Usable` or `ReadOnly` log (all were from retired logs).
    NoCurrentlyActiveLog,
}

/// Detailed verification report from [`CtSctVerifier`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtVerificationReport {
    /// Whether Chrome's CT policy is satisfied.
    pub compliant: bool,
    /// Number of valid, distinct-log SCTs accepted.
    pub valid_sct_count: usize,
    /// Distinct operators represented among valid SCTs.
    pub distinct_operators: BTreeSet<String>,
    /// Number of rejected/ignored SCTs (unknown log, duplicate log, future timestamp, retired).
    pub rejected_sct_count: usize,
    /// Specific policy failures (empty iff `compliant == true`).
    pub failures: Vec<CtPolicyFailure>,
}

/// Chrome Certificate Transparency (2022+ Operator Diversity) policy verifier.
#[derive(Debug, Clone)]
pub struct CtSctVerifier {
    logs: HashMap<[u8; 32], CtLogInfo>,
    /// Allowed future clock skew for SCT timestamps (default: 5 minutes = 300,000 ms).
    pub max_clock_skew_ms: u64,
}

impl Default for CtSctVerifier {
    fn default() -> Self {
        Self::with_chrome_default_logs()
    }
}

impl CtSctVerifier {
    /// Creates an empty verifier with no registered CT logs.
    pub fn empty() -> Self {
        Self {
            logs: HashMap::new(),
            max_clock_skew_ms: 300_000,
        }
    }

    /// Creates a verifier pre-loaded with representative Chrome-trusted CT logs across
    /// distinct operators (`Google`, `Cloudflare`, `DigiCert`, `Let's Encrypt`, `Sectigo`).
    pub fn with_chrome_default_logs() -> Self {
        let mut verifier = Self::empty();
        let seeds: &[(&str, &str, CtLogState)] = &[
            ("Google 'Argon2026h1'", "Google", CtLogState::Usable),
            ("Google 'Xenon2026h1'", "Google", CtLogState::Usable),
            ("Cloudflare 'Nimbus2026'", "Cloudflare", CtLogState::Usable),
            ("DigiCert 'Wyvern2026h1'", "DigiCert", CtLogState::Usable),
            ("DigiCert 'Sphinx2026h1'", "DigiCert", CtLogState::ReadOnly),
            ("Let's Encrypt 'Oak2026h1'", "Let's Encrypt", CtLogState::Usable),
            ("Sectigo 'Sabre2026h1'", "Sectigo", CtLogState::Usable),
            ("TrustAsia 'Log2026a'", "TrustAsia", CtLogState::Usable),
        ];
        for &(desc, op, state) in seeds {
            let log_id = sha256(desc.as_bytes());
            verifier.register_log(CtLogInfo {
                description: desc.to_string(),
                operator: op.to_string(),
                log_id,
                state,
            });
        }
        verifier
    }

    /// Registers or replaces a CT log in this verifier.
    pub fn register_log(&mut self, info: CtLogInfo) {
        self.logs.insert(info.log_id, info);
    }

    /// Looks up a registered CT log by its 32-byte Log ID.
    pub fn get_log(&self, log_id: &[u8; 32]) -> Option<&CtLogInfo> {
        self.logs.get(log_id)
    }

    /// Evaluates a slice of [`SctRecord`]s against Chrome's CT Operator-Diversity Policy.
    ///
    /// Rules enforced:
    /// - Rejects unknown/rejected logs, duplicate log IDs, weak hash algorithms (`None`/`Md5`/`Sha1`),
    ///   empty signatures, and timestamps in the future beyond `max_clock_skew_ms`.
    /// - Retired logs are accepted only if `sct.timestamp_ms < retired_at_ms`.
    /// - Requires at least 2 distinct CT log operators.
    /// - For embedded SCTs: lifetime `<= 180` days requires `>= 2` SCTs; lifetime `> 180` days
    ///   requires `>= 3` SCTs. For TLS/OCSP SCTs: requires `>= 2` SCTs.
    /// - At least one accepted SCT must belong to a currently `Usable` or `ReadOnly` log.
    pub fn verify_policy(
        &self,
        scts: &[SctRecord],
        cert_lifetime_days: u64,
        now_ms: u64,
    ) -> CtVerificationReport {
        let mut seen_logs: HashSet<[u8; 32]> = HashSet::new();
        let mut distinct_operators: BTreeSet<String> = BTreeSet::new();
        let mut valid_embedded = 0usize;
        let mut valid_non_embedded = 0usize;
        let mut has_active_log = false;
        let mut rejected_sct_count = 0usize;

        for sct in scts {
            if sct.version != 0
                || sct.signature.is_empty()
                || matches!(
                    sct.hash_alg,
                    SctHashAlgorithm::None | SctHashAlgorithm::Md5 | SctHashAlgorithm::Sha1
                )
            {
                rejected_sct_count += 1;
                continue;
            }
            if sct.timestamp_ms > now_ms.saturating_add(self.max_clock_skew_ms) {
                rejected_sct_count += 1;
                continue;
            }
            if !seen_logs.insert(sct.log_id) {
                rejected_sct_count += 1;
                continue;
            }
            let Some(log) = self.logs.get(&sct.log_id) else {
                rejected_sct_count += 1;
                continue;
            };
            match log.state {
                CtLogState::Usable | CtLogState::ReadOnly => {
                    has_active_log = true;
                }
                CtLogState::Retired { retired_at_ms } => {
                    if sct.timestamp_ms >= retired_at_ms {
                        rejected_sct_count += 1;
                        continue;
                    }
                }
                CtLogState::Rejected => {
                    rejected_sct_count += 1;
                    continue;
                }
            }

            distinct_operators.insert(log.operator.clone());
            match sct.origin {
                SctOrigin::EmbeddedInCert => valid_embedded += 1,
                SctOrigin::TlsExtension | SctOrigin::OcspStapled => valid_non_embedded += 1,
            }
        }

        let valid_sct_count = valid_embedded + valid_non_embedded;
        let required_scts = if valid_non_embedded >= 2 {
            2
        } else if cert_lifetime_days > 180 {
            3
        } else {
            2
        };

        let mut failures = Vec::new();
        if valid_sct_count < required_scts {
            failures.push(CtPolicyFailure::InsufficientValidScts {
                required: required_scts,
                actual: valid_sct_count,
            });
        }
        if distinct_operators.len() < 2 {
            failures.push(CtPolicyFailure::InsufficientOperatorDiversity {
                required_operators: 2,
                actual_operators: distinct_operators.len(),
            });
        }
        if valid_sct_count > 0 && !has_active_log {
            failures.push(CtPolicyFailure::NoCurrentlyActiveLog);
        }

        CtVerificationReport {
            compliant: failures.is_empty(),
            valid_sct_count,
            distinct_operators,
            rejected_sct_count,
            failures,
        }
    }
}

// ============================================================================
// SECTION 9: XXHASH64 (RFC 8878 CONTENT CHECKSUM) (G-09)
// ============================================================================

const XXH64_PRIME1: u64 = 0x9E3779B185EBCA87;
const XXH64_PRIME2: u64 = 0xC2B2AE3D27D4EB4F;
const XXH64_PRIME3: u64 = 0x165667B19E3779F9;
const XXH64_PRIME4: u64 = 0x85EBCA77C2B2AE63;
const XXH64_PRIME5: u64 = 0x27D4EB2F165667C5;

#[inline]
fn xxh64_round(acc: u64, input: u64) -> u64 {
    acc.wrapping_add(input.wrapping_mul(XXH64_PRIME2))
        .rotate_left(31)
        .wrapping_mul(XXH64_PRIME1)
}

#[inline]
fn xxh64_merge_round(acc: u64, val: u64) -> u64 {
    let v = xxh64_round(0, val);
    (acc ^ v)
        .wrapping_mul(XXH64_PRIME1)
        .wrapping_add(XXH64_PRIME4)
}

#[inline]
fn xxh64_avalanche(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(XXH64_PRIME2);
    h ^= h >> 29;
    h = h.wrapping_mul(XXH64_PRIME3);
    h ^= h >> 32;
    h
}

/// Computes the 64-bit `xxHash64` digest of `data` with the given `seed`.
///
/// RFC 8878 §3.1.1 uses `xxhash64(decoded_content, 0) as u32` (lowest 32 bits,
/// little-endian) as the optional frame content checksum.
pub fn xxhash64(data: &[u8], seed: u64) -> u64 {
    let mut hasher = XxHash64::new(seed);
    hasher.update(data);
    hasher.finish()
}

/// Streaming `xxHash64` state machine.
#[derive(Debug, Clone)]
pub struct XxHash64 {
    total_len: u64,
    v1: u64,
    v2: u64,
    v3: u64,
    v4: u64,
    mem: [u8; 32],
    memsize: usize,
    seed: u64,
}

impl XxHash64 {
    /// Creates a new streaming `XxHash64` hasher with `seed`.
    pub fn new(seed: u64) -> Self {
        Self {
            total_len: 0,
            v1: seed.wrapping_add(XXH64_PRIME1).wrapping_add(XXH64_PRIME2),
            v2: seed.wrapping_add(XXH64_PRIME2),
            v3: seed,
            v4: seed.wrapping_sub(XXH64_PRIME1),
            mem: [0u8; 32],
            memsize: 0,
            seed,
        }
    }

    /// Feeds additional bytes into the hash state.
    pub fn update(&mut self, data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        let mut pos = 0usize;

        if self.memsize + data.len() < 32 {
            self.mem[self.memsize..self.memsize + data.len()].copy_from_slice(data);
            self.memsize += data.len();
            return;
        }

        if self.memsize > 0 {
            let fill = 32 - self.memsize;
            self.mem[self.memsize..32].copy_from_slice(&data[..fill]);
            let block = self.mem;
            self.process_stripe(&block);
            self.memsize = 0;
            pos += fill;
        }

        while pos + 32 <= data.len() {
            let stripe: [u8; 32] = data[pos..pos + 32].try_into().unwrap_or([0u8; 32]);
            self.process_stripe(&stripe);
            pos += 32;
        }

        if pos < data.len() {
            let rem = data.len() - pos;
            self.mem[..rem].copy_from_slice(&data[pos..]);
            self.memsize = rem;
        }
    }

    #[inline]
    fn process_stripe(&mut self, stripe: &[u8; 32]) {
        let k1 = u64::from_le_bytes([
            stripe[0], stripe[1], stripe[2], stripe[3], stripe[4], stripe[5], stripe[6], stripe[7],
        ]);
        let k2 = u64::from_le_bytes([
            stripe[8], stripe[9], stripe[10], stripe[11], stripe[12], stripe[13], stripe[14], stripe[15],
        ]);
        let k3 = u64::from_le_bytes([
            stripe[16], stripe[17], stripe[18], stripe[19], stripe[20], stripe[21], stripe[22], stripe[23],
        ]);
        let k4 = u64::from_le_bytes([
            stripe[24], stripe[25], stripe[26], stripe[27], stripe[28], stripe[29], stripe[30], stripe[31],
        ]);
        self.v1 = xxh64_round(self.v1, k1);
        self.v2 = xxh64_round(self.v2, k2);
        self.v3 = xxh64_round(self.v3, k3);
        self.v4 = xxh64_round(self.v4, k4);
    }

    /// Finalizes and returns the 64-bit `xxHash64` digest.
    pub fn finish(&self) -> u64 {
        let mut h = if self.total_len >= 32 {
            let mut acc = self
                .v1
                .rotate_left(1)
                .wrapping_add(self.v2.rotate_left(7))
                .wrapping_add(self.v3.rotate_left(12))
                .wrapping_add(self.v4.rotate_left(18));
            acc = xxh64_merge_round(acc, self.v1);
            acc = xxh64_merge_round(acc, self.v2);
            acc = xxh64_merge_round(acc, self.v3);
            acc = xxh64_merge_round(acc, self.v4);
            acc
        } else {
            self.seed.wrapping_add(XXH64_PRIME5)
        };

        h = h.wrapping_add(self.total_len);

        let rem = &self.mem[..self.memsize];
        let mut idx = 0usize;
        while idx + 8 <= rem.len() {
            let k = u64::from_le_bytes([
                rem[idx],
                rem[idx + 1],
                rem[idx + 2],
                rem[idx + 3],
                rem[idx + 4],
                rem[idx + 5],
                rem[idx + 6],
                rem[idx + 7],
            ]);
            h ^= xxh64_round(0, k);
            h = h
                .rotate_left(27)
                .wrapping_mul(XXH64_PRIME1)
                .wrapping_add(XXH64_PRIME4);
            idx += 8;
        }
        if idx + 4 <= rem.len() {
            let k = u32::from_le_bytes([rem[idx], rem[idx + 1], rem[idx + 2], rem[idx + 3]]) as u64;
            h ^= k.wrapping_mul(XXH64_PRIME1);
            h = h
                .rotate_left(23)
                .wrapping_mul(XXH64_PRIME2)
                .wrapping_add(XXH64_PRIME3);
            idx += 4;
        }
        while idx < rem.len() {
            h ^= (rem[idx] as u64).wrapping_mul(XXH64_PRIME5);
            h = h.rotate_left(11).wrapping_mul(XXH64_PRIME1);
            idx += 1;
        }

        xxh64_avalanche(h)
    }
}

// ============================================================================
// SECTION 10: RFC 8878 ZSTD BITSTREAMS, FSE, AND HUFFMAN TABLES (G-10)
// ============================================================================

/// Standard Zstandard frame magic number (`0xFD2FB528`, LE `[0x28, 0xB5, 0x2F, 0xFD]`).
pub const ZSTD_MAGIC: u32 = 0xFD2F_B528;
/// Start of RFC 8878 skippable frame magic range (`0x184D2A50..=0x184D2A5F`).
pub const ZSTD_SKIPPABLE_MAGIC_START: u32 = 0x184D_2A50;
/// End of RFC 8878 skippable frame magic range.
pub const ZSTD_SKIPPABLE_MAGIC_END: u32 = 0x184D_2A5F;
/// Maximum uncompressed size of a single Zstandard block (128 KiB per RFC 8878 §3.1.1.2).
pub const ZSTD_MAX_BLOCK_SIZE: usize = 128 * 1024;
/// Default maximum window size permitted by decoder (128 MiB).
pub const ZSTD_DEFAULT_MAX_WINDOW: u64 = 128 * 1024 * 1024;

/// Errors produced during RFC 8878 `zstd` decoding or validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZstdError {
    /// Input stream ended unexpectedly.
    UnexpectedEof(&'static str),
    /// Frame magic number was neither `0xFD2FB528` nor a skippable frame magic.
    InvalidMagic(u32),
    /// Reserved bit in frame header or block header was non-zero.
    ReservedBitSet(&'static str),
    /// Block type `3` (reserved) was encountered.
    ReservedBlockType,
    /// Block size exceeded 128 KiB or window size limit.
    BlockTooLarge { size: usize, limit: usize },
    /// Frame window size exceeded configured decoder maximum.
    WindowTooLarge { window: u64, limit: u64 },
    /// Decompressed output exceeded the caller-supplied output byte limit.
    OutputLimitExceeded { limit: usize },
    /// Frame content size mismatch between header and actual decoded length.
    ContentSizeMismatch { expected: u64, actual: u64 },
    /// Content checksum (`xxHash64` low 32 bits) did not match decoded output.
    ChecksumMismatch { expected: u32, actual: u32 },
    /// External dictionary ID was requested but no matching dictionary is loaded.
    UnsupportedDictionary(u32),
    /// Malformed FSE probability distribution or table.
    InvalidFseTable(String),
    /// Malformed Huffman weights or lookup table.
    InvalidHuffmanTable(String),
    /// Treeless literals block appeared before any Huffman table was defined in this frame.
    MissingHuffmanTable,
    /// Repeat-mode sequence FSE table appeared before a prior table was defined in this frame.
    MissingRepeatFseTable(&'static str),
    /// Invalid backward bitstream (missing sentinel `1` bit or bit underflow).
    InvalidBitstream(&'static str),
    /// Sequence execution referenced out-of-bounds literals or an invalid match offset.
    CorruptSequence(String),
}

impl fmt::Display for ZstdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof(ctx) => write!(f, "unexpected EOF while reading {ctx}"),
            Self::InvalidMagic(m) => write!(f, "invalid zstd frame magic: 0x{m:08X}"),
            Self::ReservedBitSet(ctx) => write!(f, "reserved bit set in {ctx}"),
            Self::ReservedBlockType => write!(f, "reserved zstd block type (3)"),
            Self::BlockTooLarge { size, limit } => {
                write!(f, "zstd block size {size} exceeds limit {limit}")
            }
            Self::WindowTooLarge { window, limit } => {
                write!(f, "zstd window size {window} exceeds limit {limit}")
            }
            Self::OutputLimitExceeded { limit } => {
                write!(f, "zstd decoded output exceeds limit of {limit} bytes")
            }
            Self::ContentSizeMismatch { expected, actual } => {
                write!(f, "zstd content size mismatch: expected {expected}, got {actual}")
            }
            Self::ChecksumMismatch { expected, actual } => {
                write!(f, "zstd xxHash64 checksum mismatch: expected 0x{expected:08X}, got 0x{actual:08X}")
            }
            Self::UnsupportedDictionary(id) => {
                write!(f, "zstd frame requires external dictionary id {id}")
            }
            Self::InvalidFseTable(msg) => write!(f, "invalid FSE table: {msg}"),
            Self::InvalidHuffmanTable(msg) => write!(f, "invalid Huffman table: {msg}"),
            Self::MissingHuffmanTable => {
                write!(f, "treeless literals block without previous Huffman table")
            }
            Self::MissingRepeatFseTable(which) => {
                write!(f, "repeat FSE mode for {which} without previous table")
            }
            Self::InvalidBitstream(msg) => write!(f, "invalid backward bitstream: {msg}"),
            Self::CorruptSequence(msg) => write!(f, "corrupt zstd sequence: {msg}"),
        }
    }
}

impl std::error::Error for ZstdError {}

/// Forward LSB-first bit reader used for reading FSE normalized frequency tables (RFC 8878 §4.1.1).
struct ForwardBitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> ForwardBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn bits_remaining(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.bit_pos)
    }

    fn peek_bits(&self, count: u8) -> u32 {
        if count == 0 {
            return 0;
        }
        let mut val = 0u32;
        for i in 0..(count as usize) {
            let pos = self.bit_pos + i;
            let byte_idx = pos / 8;
            if byte_idx < self.data.len() {
                let bit = (self.data[byte_idx] >> (pos % 8)) & 1;
                val |= (bit as u32) << i;
            }
        }
        val
    }

    fn consume(&mut self, count: u8) -> Result<(), ZstdError> {
        let next = self.bit_pos + count as usize;
        if next > self.data.len() * 8 {
            return Err(ZstdError::UnexpectedEof("forward_bitstream"));
        }
        self.bit_pos = next;
        Ok(())
    }

    fn read_bits(&mut self, count: u8) -> Result<u32, ZstdError> {
        if (count as usize) > self.bits_remaining() {
            return Err(ZstdError::UnexpectedEof("forward_bitstream"));
        }
        let v = self.peek_bits(count);
        self.bit_pos += count as usize;
        Ok(v)
    }

    fn bytes_consumed(&self) -> usize {
        (self.bit_pos + 7) / 8
    }
}

/// Backward MSB-first bit reader with sentinel `1` bit per RFC 8878 §3.1.1.3.1 / §3.1.1.3.2.
struct BackwardBitReader<'a> {
    data: &'a [u8],
    /// Number of unread bits remaining in `[0..bits_remaining)`.
    bits_remaining: usize,
}

impl<'a> BackwardBitReader<'a> {
    /// Initializes a backward reader by locating and discarding the highest `1` sentinel bit
    /// in the final byte of `data`.
    fn new(data: &'a [u8]) -> Result<Self, ZstdError> {
        let Some(&last_byte) = data.last() else {
            return Err(ZstdError::InvalidBitstream("empty backward stream"));
        };
        if last_byte == 0 {
            return Err(ZstdError::InvalidBitstream("missing sentinel 1-bit in last byte"));
        }
        let leading_zeros = last_byte.leading_zeros() as usize;
        // Total bits in buffer minus leading zeros minus the 1 sentinel bit itself.
        let bits_remaining = data.len() * 8 - leading_zeros - 1;
        Ok(Self {
            data,
            bits_remaining,
        })
    }

    #[inline]
    fn bits_remaining(&self) -> usize {
        self.bits_remaining
    }

    /// Reads `count` bits (0..=32) from the top of the remaining backward bitstream.
    #[inline]
    fn read_bits(&mut self, count: u8) -> Result<u32, ZstdError> {
        let n = count as usize;
        if n == 0 {
            return Ok(0);
        }
        if n > self.bits_remaining {
            return Err(ZstdError::InvalidBitstream("bitstream underflow"));
        }
        let mut val = 0u32;
        for _ in 0..n {
            self.bits_remaining -= 1;
            let byte_idx = self.bits_remaining >> 3;
            let bit_idx = self.bits_remaining & 7;
            let bit = (self.data[byte_idx] >> bit_idx) & 1;
            val = (val << 1) | (bit as u32);
        }
        Ok(val)
    }

    /// Peeks up to `count` bits from the top of the remaining stream, zero-padding the LSBs
    /// if fewer than `count` bits remain (used by Huffman table lookup at stream end).
    #[inline]
    fn peek_bits_padded(&self, count: u8) -> u32 {
        let n = count as usize;
        if n == 0 {
            return 0;
        }
        let avail = self.bits_remaining.min(n);
        let mut val = 0u32;
        let mut pos = self.bits_remaining;
        for _ in 0..avail {
            pos -= 1;
            let byte_idx = pos >> 3;
            let bit_idx = pos & 7;
            let bit = (self.data[byte_idx] >> bit_idx) & 1;
            val = (val << 1) | (bit as u32);
        }
        val << (n - avail)
    }

    /// Advances (consumes) `count` bits after a peek.
    #[inline]
    fn consume(&mut self, count: u8) -> Result<(), ZstdError> {
        let n = count as usize;
        if n > self.bits_remaining {
            return Err(ZstdError::InvalidBitstream("consume underflow"));
        }
        self.bits_remaining -= n;
        Ok(())
    }
}

/// Backward bitstream writer that serializes fields in exact decoding order with the
/// required RFC 8878 sentinel `1` bit.
struct BackwardBitWriter {
    /// Fields stored as `(value, bit_width)` in the exact order `BackwardBitReader` will read them.
    fields: Vec<(u32, u8)>,
}

impl BackwardBitWriter {
    fn new() -> Self {
        Self { fields: Vec::new() }
    }

    fn push(&mut self, value: u32, num_bits: u8) {
        if num_bits > 0 {
            self.fields.push((value, num_bits));
        }
    }

    /// Finalizes the backward bitstream into bytes readable by [`BackwardBitReader`].
    fn finish(self) -> Vec<u8> {
        let payload_bits: usize = self.fields.iter().map(|&(_, nb)| nb as usize).sum();
        let total_bits = payload_bits + 1; // +1 for sentinel bit
        let total_bytes = (total_bits + 7) / 8;
        let mut out = vec![0u8; total_bytes];

        // Place sentinel `1` bit at bit index `payload_bits`.
        let set_bit = |buf: &mut [u8], bit_index: usize, bit: u8| {
            if bit != 0 {
                buf[bit_index >> 3] |= 1u8 << (bit_index & 7);
            }
        };

        set_bit(&mut out, payload_bits, 1);
        let mut cursor = payload_bits;
        for (val, nb) in self.fields {
            for shift in (0..nb).rev() {
                cursor -= 1;
                let bit = ((val >> shift) & 1) as u8;
                set_bit(&mut out, cursor, bit);
            }
        }
        out
    }
}

/// Single state entry in a Finite State Entropy (FSE / tANS) decoding table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FseEntry {
    /// Decoded symbol for this state.
    pub symbol: u8,
    /// Number of bits to read for the next state transition.
    pub num_bits: u8,
    /// Baseline added to the read bits to obtain the next state index.
    pub baseline: u16,
}

/// RFC 8878 Finite State Entropy (FSE) decoding table supporting predefined, RLE,
/// and custom normalized-distribution tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FseTable {
    accuracy_log: u8,
    entries: Vec<FseEntry>,
}

/// RFC 8878 §3.1.1.3.2.2 default Literals Length FSE distribution (accuracy log 6, 36 symbols).
const LL_DEFAULT_DISTRIBUTION: [i16; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1,
    2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1,
    -1, -1, -1, -1,
];

/// RFC 8878 §3.1.1.3.2.2 default Match Length FSE distribution (accuracy log 6, 53 symbols).
const ML_DEFAULT_DISTRIBUTION: [i16; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1,
    -1, -1, -1, -1, -1,
];

/// RFC 8878 §3.1.1.3.2.2 default Offset Code FSE distribution (accuracy log 5, 29 symbols).
const OF_DEFAULT_DISTRIBUTION: [i16; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];

impl FseTable {
    /// Builds an RLE FSE table that always outputs `symbol` with 0-bit transitions.
    pub fn from_rle(symbol: u8) -> Self {
        Self {
            accuracy_log: 0,
            entries: vec![FseEntry {
                symbol,
                num_bits: 0,
                baseline: 0,
            }],
        }
    }

    /// Builds the RFC 8878 predefined Literals Length FSE table.
    pub fn predefined_literals_length() -> Result<Self, ZstdError> {
        Self::from_distribution(&LL_DEFAULT_DISTRIBUTION, 6)
    }

    /// Builds the RFC 8878 predefined Match Length FSE table.
    pub fn predefined_match_length() -> Result<Self, ZstdError> {
        Self::from_distribution(&ML_DEFAULT_DISTRIBUTION, 6)
    }

    /// Builds the RFC 8878 predefined Offset Code FSE table.
    pub fn predefined_offset() -> Result<Self, ZstdError> {
        Self::from_distribution(&OF_DEFAULT_DISTRIBUTION, 5)
    }

    /// Constructs an `FseTable` from a normalized probability distribution and `accuracy_log`.
    pub fn from_distribution(dist: &[i16], accuracy_log: u8) -> Result<Self, ZstdError> {
        if accuracy_log > 12 {
            return Err(ZstdError::InvalidFseTable(format!(
                "accuracy_log {accuracy_log} exceeds maximum 12"
            )));
        }
        let table_size = 1usize << accuracy_log;
        let table_mask = table_size - 1;
        let step = (table_size >> 1) + (table_size >> 3) + 3;

        let mut symbols = vec![0u8; table_size];
        let mut next_state = vec![0u32; dist.len()];
        let mut high_threshold = table_size;
        let mut sum: i32 = 0;

        for (sym, &prob) in dist.iter().enumerate() {
            if prob == -1 {
                if high_threshold == 0 {
                    return Err(ZstdError::InvalidFseTable("high_threshold underflow".into()));
                }
                high_threshold -= 1;
                symbols[high_threshold] = sym as u8;
                next_state[sym] = 1;
                sum += 1;
            } else if prob > 0 {
                sum += prob as i32;
                next_state[sym] = prob as u32;
            } else if prob < -1 {
                return Err(ZstdError::InvalidFseTable(format!(
                    "negative probability {prob} < -1"
                )));
            }
        }

        if sum as usize != table_size {
            return Err(ZstdError::InvalidFseTable(format!(
                "probability sum {sum} != table_size {table_size}"
            )));
        }

        let mut pos = 0usize;
        for (sym, &prob) in dist.iter().enumerate() {
            if prob <= 0 {
                continue;
            }
            for _ in 0..prob {
                symbols[pos] = sym as u8;
                loop {
                    pos = (pos + step) & table_mask;
                    if pos < high_threshold {
                        break;
                    }
                }
            }
        }
        if pos != 0 {
            return Err(ZstdError::InvalidFseTable(
                "FSE symbol spreading did not return to position 0".into(),
            ));
        }

        let mut entries = Vec::with_capacity(table_size);
        for &sym in &symbols {
            let ns = next_state[sym as usize];
            next_state[sym as usize] += 1;
            let high_bit = 31 - ns.leading_zeros();
            let num_bits = accuracy_log.saturating_sub(high_bit as u8);
            let baseline = ((ns as usize) << num_bits)
                .checked_sub(table_size)
                .ok_or_else(|| ZstdError::InvalidFseTable("baseline underflow".into()))?;
            entries.push(FseEntry {
                symbol: sym,
                num_bits,
                baseline: baseline as u16,
            });
        }

        Ok(Self {
            accuracy_log,
            entries,
        })
    }

    /// Decodes a compressed FSE distribution header from `data` per RFC 8878 §4.1.1,
    /// returning `(FseTable, bytes_consumed)`.
    pub fn decode_header(
        data: &[u8],
        max_symbol: usize,
        max_accuracy_log: u8,
    ) -> Result<(Self, usize), ZstdError> {
        let mut br = ForwardBitReader::new(data);
        let accuracy_log = (br.read_bits(4)? as u8) + 5;
        if accuracy_log > max_accuracy_log {
            return Err(ZstdError::InvalidFseTable(format!(
                "header accuracy_log {accuracy_log} > max {max_accuracy_log}"
            )));
        }

        let mut remaining: i32 = (1i32 << accuracy_log) + 1;
        let mut threshold: i32 = 1i32 << accuracy_log;
        let mut nb_bits: u8 = accuracy_log + 1;
        let mut dist = vec![0i16; max_symbol + 1];
        let mut sym = 0usize;
        let mut prev_is_zero = false;

        while remaining > 1 && sym <= max_symbol {
            if prev_is_zero {
                loop {
                    let repeat = br.read_bits(2)? as usize;
                    sym += repeat;
                    if repeat < 3 {
                        break;
                    }
                }
                if sym > max_symbol {
                    break;
                }
            }

            let max_val = (2 * threshold - 1) - remaining;
            let lower_bits = nb_bits - 1;
            let small = br.peek_bits(lower_bits) as i32;
            let count: i32;
            if small < max_val {
                br.consume(lower_bits)?;
                count = small;
            } else {
                let full = br.peek_bits(nb_bits) as i32;
                br.consume(nb_bits)?;
                count = if full >= threshold {
                    full - max_val
                } else {
                    full
                };
            }

            let prob = count - 1;
            if prob == -1 {
                remaining -= 1;
            } else {
                remaining -= prob;
            }
            if remaining < 1 {
                return Err(ZstdError::InvalidFseTable(
                    "normalized distribution overflowed table size".into(),
                ));
            }
            dist[sym] = prob as i16;
            sym += 1;
            prev_is_zero = prob == 0;

            while remaining < threshold {
                nb_bits -= 1;
                threshold >>= 1;
            }
        }

        if remaining != 1 {
            return Err(ZstdError::InvalidFseTable(format!(
                "FSE distribution ended with remaining={remaining} (expected 1)"
            )));
        }

        dist.truncate(sym);
        let table = Self::from_distribution(&dist, accuracy_log)?;
        Ok((table, br.bytes_consumed()))
    }

    /// Returns the accuracy log (`log2(table_size)`).
    pub fn accuracy_log(&self) -> u8 {
        self.accuracy_log
    }

    /// Returns the number of states in this FSE table.
    pub fn table_size(&self) -> usize {
        self.entries.len()
    }

    /// Looks up the entry for `state`.
    #[inline]
    pub fn entry(&self, state: usize) -> Result<FseEntry, ZstdError> {
        self.entries
            .get(state)
            .copied()
            .ok_or_else(|| ZstdError::InvalidFseTable(format!("state {state} out of range")))
    }

    /// Computes the exact inverse FSE state sequence `(init_state, transitions)` for encoding
    /// `symbols` in forward decoding order using this FSE table.
    ///
    /// Returns `(initial_state, Vec<(bits_value, num_bits)>)` where `transitions.len() == symbols.len() - 1`.
    pub fn encode_symbols(&self, symbols: &[u8]) -> Result<(u32, Vec<(u32, u8)>), ZstdError> {
        if symbols.is_empty() {
            return Err(ZstdError::InvalidFseTable("cannot encode empty symbol slice".into()));
        }
        // Start from the last symbol: pick any state that outputs `symbols[n-1]`.
        let last_sym = *symbols.last().unwrap();
        let mut target_state = self
            .entries
            .iter()
            .position(|e| e.symbol == last_sym)
            .ok_or_else(|| {
                ZstdError::InvalidFseTable(format!("symbol {last_sym} not present in FSE table"))
            })?;

        let mut rev_transitions: Vec<(u32, u8)> = Vec::with_capacity(symbols.len() - 1);

        // Walk backwards from `n-2` down to `0` finding the unique state whose transition covers `target_state`.
        for &sym in symbols[..symbols.len() - 1].iter().rev() {
            let mut found = None;
            for (state_idx, entry) in self.entries.iter().enumerate() {
                if entry.symbol != sym {
                    continue;
                }
                let base = entry.baseline as usize;
                let span = 1usize << entry.num_bits;
                if target_state >= base && target_state < base + span {
                    let bits_val = (target_state - base) as u32;
                    found = Some((state_idx, bits_val, entry.num_bits));
                    break;
                }
            }
            let (prev_state, bits_val, num_bits) = found.ok_or_else(|| {
                ZstdError::InvalidFseTable(format!(
                    "no reverse FSE transition for symbol {sym} -> state {target_state}"
                ))
            })?;
            rev_transitions.push((bits_val, num_bits));
            target_state = prev_state;
        }

        rev_transitions.reverse();
        Ok((target_state as u32, rev_transitions))
    }
}

/// Single entry in a Zstandard canonical Huffman decoding lookup table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZstdHuffmanEntry {
    /// Decoded literal byte.
    pub symbol: u8,
    /// Bit length of this symbol's canonical prefix code.
    pub num_bits: u8,
}

/// RFC 8878 §4.2 Zstandard Canonical Huffman decoding table (with encoding support).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZstdHuffmanTable {
    max_bits: u8,
    table: Vec<ZstdHuffmanEntry>,
    /// Per-symbol `(code, num_bits)` for encoding literals back into valid Zstd Huffman streams.
    encode_codes: Vec<(u32, u8)>,
    /// Per-symbol weights (`0..=max_bits`) for serializing direct 4-bit weight headers.
    weights: Vec<u8>,
}

impl ZstdHuffmanTable {
    /// Builds a `ZstdHuffmanTable` from explicit symbol weights (including the last symbol's weight).
    pub fn from_weights(weights: &[u8]) -> Result<Self, ZstdError> {
        if weights.is_empty() || weights.len() > 256 {
            return Err(ZstdError::InvalidHuffmanTable(
                "weight count must be in 1..=256".into(),
            ));
        }
        let mut rank_count = [0usize; 12];
        let mut weight_sum = 0usize;
        for &w in weights {
            if w > 11 {
                return Err(ZstdError::InvalidHuffmanTable(format!(
                    "invalid Huffman weight {w} > 11"
                )));
            }
            if w > 0 {
                rank_count[w as usize] += 1;
                weight_sum += 1usize << (w - 1);
            }
        }
        if weight_sum == 0 || !weight_sum.is_power_of_two() {
            return Err(ZstdError::InvalidHuffmanTable(format!(
                "Huffman weight sum {weight_sum} is not a power of 2"
            )));
        }
        let max_bits = weight_sum.trailing_zeros() as u8;
        if max_bits == 0 || max_bits > 11 {
            return Err(ZstdError::InvalidHuffmanTable(format!(
                "invalid Huffman max_bits={max_bits} (must be 1..=11)"
            )));
        }
        let table_size = weight_sum;

        let mut rank_start = [0usize; 13];
        let mut next_start = 0usize;
        for w in 1..=(max_bits as usize) {
            rank_start[w] = next_start;
            next_start += rank_count[w] * (1usize << (w - 1));
        }

        let mut table = vec![
            ZstdHuffmanEntry {
                symbol: 0,
                num_bits: 0,
            };
            table_size
        ];
        let mut encode_codes = vec![(0u32, 0u8); 256];

        for (sym, &w) in weights.iter().enumerate() {
            if w == 0 {
                continue;
            }
            let span = 1usize << (w - 1);
            let start = rank_start[w as usize];
            rank_start[w as usize] += span;
            let nb = max_bits + 1 - w;
            let code = (start >> (w - 1)) as u32;
            encode_codes[sym] = (code, nb);
            for slot in &mut table[start..start + span] {
                *slot = ZstdHuffmanEntry {
                    symbol: sym as u8,
                    num_bits: nb,
                };
            }
        }

        Ok(Self {
            max_bits,
            table,
            encode_codes,
            weights: weights.to_vec(),
        })
    }

    /// Parses an RFC 8878 §4.2.1 Huffman Tree Description (direct 4-bit or FSE-compressed weights),
    /// returning `(ZstdHuffmanTable, bytes_consumed)`.
    pub fn decode_header(data: &[u8]) -> Result<(Self, usize), ZstdError> {
        let Some(&header_byte) = data.first() else {
            return Err(ZstdError::UnexpectedEof("huffman_header_byte"));
        };

        let (mut weights, consumed) = if header_byte >= 128 {
            // Direct 4-bit representation: `num_weights = header_byte - 127`
            let num_weights = (header_byte - 127) as usize;
            let byte_count = (num_weights + 1) / 2;
            if data.len() < 1 + byte_count {
                return Err(ZstdError::UnexpectedEof("huffman_direct_weights"));
            }
            let mut w = Vec::with_capacity(num_weights + 1);
            for i in 0..num_weights {
                let b = data[1 + i / 2];
                let nibble = if i % 2 == 0 { b >> 4 } else { b & 0x0F };
                if nibble > 11 {
                    return Err(ZstdError::InvalidHuffmanTable(format!(
                        "direct weight {nibble} > 11"
                    )));
                }
                w.push(nibble);
            }
            (w, 1 + byte_count)
        } else {
            // FSE-compressed weights (header_byte = compressed_size in bytes)
            let comp_size = header_byte as usize;
            if comp_size == 0 || data.len() < 1 + comp_size {
                return Err(ZstdError::UnexpectedEof("huffman_fse_weights"));
            }
            let payload = &data[1..1 + comp_size];
            let (fse_table, fse_hdr_len) = FseTable::decode_header(payload, 12, 6)?;
            if fse_hdr_len >= payload.len() {
                return Err(ZstdError::InvalidHuffmanTable(
                    "empty FSE weight bitstream".into(),
                ));
            }
            let mut br = BackwardBitReader::new(&payload[fse_hdr_len..])?;
            let al = fse_table.accuracy_log();
            let mut state1 = br.read_bits(al)? as usize;
            let mut state2 = br.read_bits(al)? as usize;
            let mut w = Vec::with_capacity(256);

            loop {
                let e1 = fse_table.entry(state1)?;
                w.push(e1.symbol);
                if br.bits_remaining() < e1.num_bits as usize {
                    w.push(fse_table.entry(state2)?.symbol);
                    break;
                }
                state1 = e1.baseline as usize + br.read_bits(e1.num_bits)? as usize;

                let e2 = fse_table.entry(state2)?;
                w.push(e2.symbol);
                if br.bits_remaining() < e2.num_bits as usize {
                    w.push(fse_table.entry(state1)?.symbol);
                    break;
                }
                state2 = e2.baseline as usize + br.read_bits(e2.num_bits)? as usize;

                if w.len() > 255 {
                    return Err(ZstdError::InvalidHuffmanTable(
                        "FSE decoded > 255 Huffman weights".into(),
                    ));
                }
            }
            (w, 1 + comp_size)
        };

        // Reconstruct final implicit weight from `2^max_bits - weight_sum`
        let mut weight_sum = 0usize;
        for &wt in &weights {
            if wt > 0 {
                weight_sum += 1usize << (wt - 1);
            }
        }
        if weight_sum == 0 {
            return Err(ZstdError::InvalidHuffmanTable(
                "all Huffman weights are zero".into(),
            ));
        }
        let max_bits = (usize::BITS - weight_sum.leading_zeros()) as u8;
        if max_bits > 11 {
            return Err(ZstdError::InvalidHuffmanTable(format!(
                "reconstructed max_bits {max_bits} > 11"
            )));
        }
        let total = 1usize << max_bits;
        let left = total - weight_sum;
        if left == 0 || !left.is_power_of_two() {
            return Err(ZstdError::InvalidHuffmanTable(format!(
                "remaining Huffman weight {left} is not a power of 2"
            )));
        }
        let last_weight = (left.trailing_zeros() as u8) + 1;
        weights.push(last_weight);

        let table = Self::from_weights(&weights)?;
        Ok((table, consumed))
    }

    /// Builds a balanced Huffman table for a given set of observed literal bytes (for encoding).
    pub fn build_for_literals(literals: &[u8]) -> Result<Self, ZstdError> {
        let mut counts = [0u64; 256];
        for &b in literals {
            counts[b as usize] += 1;
        }
        let mut present: Vec<(usize, u64)> = counts
            .iter()
            .enumerate()
            .filter(|&(_, &c)| c > 0)
            .map(|(sym, &c)| (sym, c))
            .collect();
        if present.len() < 2 {
            return Err(ZstdError::InvalidHuffmanTable(
                "Huffman encoding requires at least 2 distinct symbols".into(),
            ));
        }
        // Build an exact canonical code-length tree using a min-heap (sorted by frequency),
        // then clamp max depth to <= 11 if needed.
        let mut lengths = build_huffman_lengths(&mut present, 11);
        let max_bits = *lengths.iter().max().unwrap_or(&1);
        let max_sym = lengths
            .iter()
            .enumerate()
            .rev()
            .find(|&(_, &l)| l > 0)
            .map(|(i, _)| i)
            .unwrap_or(0);
        let mut weights = vec![0u8; max_sym + 1];
        for sym in 0..=max_sym {
            if lengths[sym] > 0 {
                weights[sym] = max_bits + 1 - lengths[sym];
            }
        }
        let _ = &mut lengths;
        Self::from_weights(&weights)
    }

    /// Serializes this Huffman table using RFC 8878 direct 4-bit weights (when `weights.len() <= 128`).
    pub fn encode_direct_header(&self) -> Result<Vec<u8>, ZstdError> {
        if self.weights.len() < 2 || self.weights.len() > 128 {
            return Err(ZstdError::InvalidHuffmanTable(
                "direct 4-bit header supports 2..=128 symbol weights".into(),
            ));
        }
        // Last weight is omitted because the decoder reconstructs it.
        let num_explicit = self.weights.len() - 1;
        let header_byte = (num_explicit + 127) as u8;
        let mut out = Vec::with_capacity(1 + (num_explicit + 1) / 2);
        out.push(header_byte);
        let mut i = 0usize;
        while i < num_explicit {
            let hi = self.weights[i] & 0x0F;
            let lo = if i + 1 < num_explicit {
                self.weights[i + 1] & 0x0F
            } else {
                0
            };
            out.push((hi << 4) | lo);
            i += 2;
        }
        Ok(out)
    }

    /// Encodes `literals` into a single valid RFC 8878 backward Huffman bitstream.
    pub fn encode_stream(&self, literals: &[u8]) -> Result<Vec<u8>, ZstdError> {
        let mut bw = BackwardBitWriter::new();
        for &b in literals {
            let (code, nb) = self.encode_codes[b as usize];
            if nb == 0 {
                return Err(ZstdError::InvalidHuffmanTable(format!(
                    "literal byte 0x{b:02X} has no code in Huffman table"
                )));
            }
            bw.push(code, nb);
        }
        Ok(bw.finish())
    }

    /// Decodes a single RFC 8878 Huffman backward bitstream into `out`.
    pub fn decode_stream(
        &self,
        stream: &[u8],
        expected_len: Option<usize>,
        out: &mut Vec<u8>,
    ) -> Result<(), ZstdError> {
        let mut br = BackwardBitReader::new(stream)?;
        let start_len = out.len();
        while br.bits_remaining() > 0 {
            let peek = br.peek_bits_padded(self.max_bits) as usize;
            let entry = self.table[peek];
            if entry.num_bits == 0 || (entry.num_bits as usize) > br.bits_remaining() {
                return Err(ZstdError::InvalidBitstream(
                    "Huffman symbol bit length exceeds remaining bits",
                ));
            }
            br.consume(entry.num_bits)?;
            out.push(entry.symbol);
            if let Some(exp) = expected_len {
                if out.len() - start_len > exp {
                    return Err(ZstdError::InvalidBitstream(
                        "Huffman stream exceeded regenerated literal count",
                    ));
                }
            }
        }
        if let Some(exp) = expected_len {
            if out.len() - start_len != exp {
                return Err(ZstdError::InvalidBitstream(
                    "Huffman stream produced wrong literal count",
                ));
            }
        }
        Ok(())
    }

    /// Returns the maximum bit length (`1..=11`) of this Huffman table.
    pub fn max_bits(&self) -> u8 {
        self.max_bits
    }
}

/// Computes canonical Kraft-balanced Huffman code lengths capped at `max_depth` (<= 11).
fn build_huffman_lengths(present: &mut [(usize, u64)], max_depth: u8) -> [u8; 256] {
    #[derive(Clone)]
    struct Node {
        weight: u64,
        syms: Vec<usize>,
    }

    present.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let mut nodes: Vec<Node> = present
        .iter()
        .map(|&(sym, w)| Node {
            weight: w,
            syms: vec![sym],
        })
        .collect();
    let mut depths = [0u8; 256];

    while nodes.len() > 1 {
        nodes.sort_by(|a, b| a.weight.cmp(&b.weight));
        let left = nodes.remove(0);
        let right = nodes.remove(0);
        let mut merged = Vec::with_capacity(left.syms.len() + right.syms.len());
        for s in left.syms {
            depths[s] = depths[s].saturating_add(1);
            merged.push(s);
        }
        for s in right.syms {
            depths[s] = depths[s].saturating_add(1);
            merged.push(s);
        }
        nodes.push(Node {
            weight: left.weight.saturating_add(right.weight),
            syms: merged,
        });
    }

    // Clamp depths to `max_depth` and rebalance Kraft sum to `1 << max_depth` if any symbol overflowed.
    if depths.iter().any(|&d| d > max_depth) {
        let mut syms: Vec<(usize, u8)> = present
            .iter()
            .map(|&(s, _)| (s, depths[s].min(max_depth)))
            .collect();
        let target: i64 = 1i64 << max_depth;
        let mut kraft: i64 = syms
            .iter()
            .map(|&(_, d)| 1i64 << (max_depth - d))
            .sum();
        // Reduce oversubscription by lengthening shortest codes first
        while kraft > target {
            syms.sort_by_key(|&(_, d)| d);
            for item in &mut syms {
                if item.1 < max_depth {
                    let old_c = 1i64 << (max_depth - item.1);
                    item.1 += 1;
                    let new_c = 1i64 << (max_depth - item.1);
                    kraft -= old_c - new_c;
                    if kraft <= target {
                        break;
                    }
                }
            }
        }
        // Fill undersubscription by shortening deepest codes
        while kraft < target {
            syms.sort_by(|a, b| b.1.cmp(&a.1));
            for item in &mut syms {
                if item.1 > 1 {
                    let add = 1i64 << (max_depth - item.1);
                    if kraft + add <= target {
                        item.1 -= 1;
                        kraft += add;
                        if kraft == target {
                            break;
                        }
                    }
                }
            }
        }
        depths = [0u8; 256];
        for (s, d) in syms {
            depths[s] = d;
        }
    }

    depths
}

// ============================================================================
// SECTION 11: RFC 8878 ZSTD FRAME DECODER (G-11)
// ============================================================================

/// Literals Length `(baseline, extra_bits)` table for codes `0..=35` (RFC 8878 §3.1.1.3.2.1).
const LL_TABLE: [(u32, u8); 36] = [
    (0, 0), (1, 0), (2, 0), (3, 0), (4, 0), (5, 0), (6, 0), (7, 0),
    (8, 0), (9, 0), (10, 0), (11, 0), (12, 0), (13, 0), (14, 0), (15, 0),
    (16, 1), (18, 1), (20, 1), (22, 1), (24, 2), (28, 2), (32, 3), (40, 3),
    (48, 4), (64, 6), (128, 7), (256, 8), (512, 9), (1024, 10), (2048, 11), (4096, 12),
    (8192, 13), (16384, 14), (32768, 15), (65536, 16),
];

/// Match Length `(baseline, extra_bits)` table for codes `0..=52` (RFC 8878 §3.1.1.3.2.1).
const ML_TABLE: [(u32, u8); 53] = [
    (3, 0), (4, 0), (5, 0), (6, 0), (7, 0), (8, 0), (9, 0), (10, 0),
    (11, 0), (12, 0), (13, 0), (14, 0), (15, 0), (16, 0), (17, 0), (18, 0),
    (19, 0), (20, 0), (21, 0), (22, 0), (23, 0), (24, 0), (25, 0), (26, 0),
    (27, 0), (28, 0), (29, 0), (30, 0), (31, 0), (32, 0), (33, 0), (34, 0),
    (35, 1), (37, 1), (39, 1), (41, 1), (43, 2), (47, 2), (51, 3), (59, 3),
    (67, 4), (83, 4), (99, 5), (131, 7), (259, 8), (515, 9), (1027, 10), (2051, 11),
    (4099, 12), (8195, 13), (16387, 14), (32771, 15), (65539, 16),
];

/// Parsed RFC 8878 §3.1.1.1 Zstandard Frame Header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZstdFrameHeader {
    /// Whether `Single_Segment_Flag` is set (window size equals `content_size`).
    pub single_segment: bool,
    /// Whether a trailing 4-byte `xxHash64` checksum is present.
    pub content_checksum: bool,
    /// Optional external dictionary ID.
    pub dictionary_id: Option<u32>,
    /// Effective window size in bytes.
    pub window_size: u64,
    /// Optional uncompressed frame content size in bytes.
    pub content_size: Option<u64>,
    /// Total header size in bytes (including the 4-byte magic).
    pub header_size: usize,
}

impl ZstdFrameHeader {
    /// Parses a Zstandard frame header starting at the 4-byte magic (`0xFD2FB528`).
    pub fn parse(data: &[u8]) -> Result<Self, ZstdError> {
        if data.len() < 5 {
            return Err(ZstdError::UnexpectedEof("frame_header"));
        }
        let magic = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        if magic != ZSTD_MAGIC {
            return Err(ZstdError::InvalidMagic(magic));
        }

        let fhd = data[4];
        let fcs_flag = fhd >> 6;
        let single_segment = (fhd & 0x20) != 0;
        let unused_bit = (fhd & 0x10) != 0;
        let reserved_bit = (fhd & 0x08) != 0;
        let content_checksum = (fhd & 0x04) != 0;
        let dict_id_flag = fhd & 0x03;

        if unused_bit || reserved_bit {
            return Err(ZstdError::ReservedBitSet("Frame_Header_Descriptor"));
        }

        let mut pos = 5usize;

        // Window Descriptor (present iff !single_segment)
        let mut window_size = if !single_segment {
            let wd = *data
                .get(pos)
                .ok_or(ZstdError::UnexpectedEof("Window_Descriptor"))?;
            pos += 1;
            let exponent = (wd >> 3) as u32;
            let mantissa = (wd & 0x07) as u64;
            let base = 1u64 << (10 + exponent);
            base + (base / 8) * mantissa
        } else {
            0
        };

        // Dictionary ID (0, 1, 2, or 4 bytes)
        let dict_id_len = match dict_id_flag {
            0 => 0usize,
            1 => 1,
            2 => 2,
            3 => 4,
            _ => unreachable!(),
        };
        let dictionary_id = if dict_id_len > 0 {
            if pos + dict_id_len > data.len() {
                return Err(ZstdError::UnexpectedEof("Dictionary_ID"));
            }
            let id = match dict_id_len {
                1 => data[pos] as u32,
                2 => u16::from_le_bytes([data[pos], data[pos + 1]]) as u32,
                4 => u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]),
                _ => unreachable!(),
            };
            pos += dict_id_len;
            Some(id)
        } else {
            None
        };

        // Frame Content Size (0, 1, 2, 4, or 8 bytes)
        let content_size = match (fcs_flag, single_segment) {
            (0, false) => None,
            (0, true) => {
                let b = *data
                    .get(pos)
                    .ok_or(ZstdError::UnexpectedEof("Frame_Content_Size_1"))?;
                pos += 1;
                Some(b as u64)
            }
            (1, _) => {
                if pos + 2 > data.len() {
                    return Err(ZstdError::UnexpectedEof("Frame_Content_Size_2"));
                }
                let v = u16::from_le_bytes([data[pos], data[pos + 1]]) as u64 + 256;
                pos += 2;
                Some(v)
            }
            (2, _) => {
                if pos + 4 > data.len() {
                    return Err(ZstdError::UnexpectedEof("Frame_Content_Size_4"));
                }
                let v = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
                    as u64;
                pos += 4;
                Some(v)
            }
            (3, _) => {
                if pos + 8 > data.len() {
                    return Err(ZstdError::UnexpectedEof("Frame_Content_Size_8"));
                }
                let v = u64::from_le_bytes([
                    data[pos],
                    data[pos + 1],
                    data[pos + 2],
                    data[pos + 3],
                    data[pos + 4],
                    data[pos + 5],
                    data[pos + 6],
                    data[pos + 7],
                ]);
                pos += 8;
                Some(v)
            }
            _ => unreachable!(),
        };

        if single_segment {
            window_size = content_size.unwrap_or(0);
        }

        Ok(Self {
            single_segment,
            content_checksum,
            dictionary_id,
            window_size,
            content_size,
            header_size: pos,
        })
    }
}

/// Statistics captured during a [`ZstdDecoder`] decode run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ZstdDecodeStats {
    /// Number of standard Zstandard frames decoded.
    pub frames_decoded: usize,
    /// Number of skippable frames skipped.
    pub skippable_frames_skipped: usize,
    /// Number of Raw blocks decoded.
    pub raw_blocks: usize,
    /// Number of RLE blocks decoded.
    pub rle_blocks: usize,
    /// Number of Compressed blocks decoded.
    pub compressed_blocks: usize,
    /// Total sequences executed across all compressed blocks.
    pub sequences_executed: usize,
    /// Number of `xxHash64` checksums verified.
    pub checksums_verified: usize,
}

/// Per-frame mutable decoding state persisted across blocks within a single Zstandard frame.
struct FrameState {
    huffman_table: Option<ZstdHuffmanTable>,
    ll_table: Option<FseTable>,
    of_table: Option<FseTable>,
    ml_table: Option<FseTable>,
    repeat_offsets: [usize; 3],
}

impl FrameState {
    fn new() -> Self {
        Self {
            huffman_table: None,
            ll_table: None,
            of_table: None,
            ml_table: None,
            repeat_offsets: [1, 4, 8],
        }
    }
}

/// Pure-Rust RFC 8878 Zstandard (`zstd`) decompressor.
///
/// Supports multi-frame streams, skippable frames, Raw/RLE/Compressed blocks,
/// Raw/RLE/Huffman/Treeless literals (1-stream & 4-stream), Predefined/RLE/Custom/Repeat FSE
/// sequences, repeat offsets `[1, 4, 8]`, and `xxHash64` content checksum verification.
#[derive(Debug, Clone)]
pub struct ZstdDecoder {
    max_window_size: u64,
    output_limit: usize,
}

impl Default for ZstdDecoder {
    fn default() -> Self {
        Self::new(64 * 1024 * 1024)
    }
}

impl ZstdDecoder {
    /// Creates a new `ZstdDecoder` enforcing `output_limit` bytes of maximum decompressed output.
    pub fn new(output_limit: usize) -> Self {
        Self {
            max_window_size: ZSTD_DEFAULT_MAX_WINDOW,
            output_limit,
        }
    }

    /// Sets the maximum permitted window size in bytes.
    pub fn with_max_window_size(mut self, max_window_size: u64) -> Self {
        self.max_window_size = max_window_size;
        self
    }

    /// Decompresses a complete Zstandard stream (one or more frames) and returns `(bytes, stats)`.
    pub fn decode_with_stats(&self, input: &[u8]) -> Result<(Vec<u8>, ZstdDecodeStats), ZstdError> {
        let mut out = Vec::new();
        let mut stats = ZstdDecodeStats::default();
        let mut pos = 0usize;

        if input.is_empty() {
            return Err(ZstdError::UnexpectedEof("empty_zstd_stream"));
        }

        while pos < input.len() {
            if pos + 4 > input.len() {
                return Err(ZstdError::UnexpectedEof("frame_magic"));
            }
            let magic = u32::from_le_bytes([
                input[pos],
                input[pos + 1],
                input[pos + 2],
                input[pos + 3],
            ]);

            if (ZSTD_SKIPPABLE_MAGIC_START..=ZSTD_SKIPPABLE_MAGIC_END).contains(&magic) {
                if pos + 8 > input.len() {
                    return Err(ZstdError::UnexpectedEof("skippable_frame_size"));
                }
                let skip_size = u32::from_le_bytes([
                    input[pos + 4],
                    input[pos + 5],
                    input[pos + 6],
                    input[pos + 7],
                ]) as usize;
                pos += 8;
                if pos + skip_size > input.len() {
                    return Err(ZstdError::UnexpectedEof("skippable_frame_payload"));
                }
                pos += skip_size;
                stats.skippable_frames_skipped += 1;
                continue;
            }

            if magic != ZSTD_MAGIC {
                return Err(ZstdError::InvalidMagic(magic));
            }

            let consumed = self.decode_single_frame(&input[pos..], &mut out, &mut stats)?;
            pos += consumed;
            stats.frames_decoded += 1;
        }

        Ok((out, stats))
    }

    /// Decompresses a complete Zstandard stream into a `Vec<u8>`.
    pub fn decode(&self, input: &[u8]) -> Result<Vec<u8>, ZstdError> {
        let (out, _) = self.decode_with_stats(input)?;
        Ok(out)
    }

    fn decode_single_frame(
        &self,
        frame: &[u8],
        out: &mut Vec<u8>,
        stats: &mut ZstdDecodeStats,
    ) -> Result<usize, ZstdError> {
        let header = ZstdFrameHeader::parse(frame)?;
        if let Some(dict_id) = header.dictionary_id {
            return Err(ZstdError::UnsupportedDictionary(dict_id));
        }
        if header.window_size > self.max_window_size {
            return Err(ZstdError::WindowTooLarge {
                window: header.window_size,
                limit: self.max_window_size,
            });
        }
        if let Some(cs) = header.content_size {
            if out.len().saturating_add(cs as usize) > self.output_limit {
                return Err(ZstdError::OutputLimitExceeded {
                    limit: self.output_limit,
                });
            }
        }

        let frame_out_start = out.len();
        let mut pos = header.header_size;
        let mut state = FrameState::new();
        let max_block_uncompressed = if header.window_size > 0 {
            (header.window_size as usize).min(ZSTD_MAX_BLOCK_SIZE)
        } else {
            ZSTD_MAX_BLOCK_SIZE
        };

        loop {
            if pos + 3 > frame.len() {
                return Err(ZstdError::UnexpectedEof("block_header"));
            }
            let bh = (frame[pos] as u32)
                | ((frame[pos + 1] as u32) << 8)
                | ((frame[pos + 2] as u32) << 16);
            pos += 3;

            let last_block = (bh & 1) != 0;
            let block_type = (bh >> 1) & 0x03;
            let block_size = (bh >> 3) as usize;

            match block_type {
                // Raw_Block
                0 => {
                    if block_size > max_block_uncompressed {
                        return Err(ZstdError::BlockTooLarge {
                            size: block_size,
                            limit: max_block_uncompressed,
                        });
                    }
                    if pos + block_size > frame.len() {
                        return Err(ZstdError::UnexpectedEof("raw_block"));
                    }
                    if out.len() + block_size > self.output_limit {
                        return Err(ZstdError::OutputLimitExceeded {
                            limit: self.output_limit,
                        });
                    }
                    out.extend_from_slice(&frame[pos..pos + block_size]);
                    pos += block_size;
                    stats.raw_blocks += 1;
                }
                // RLE_Block
                1 => {
                    if block_size > max_block_uncompressed {
                        return Err(ZstdError::BlockTooLarge {
                            size: block_size,
                            limit: max_block_uncompressed,
                        });
                    }
                    let byte = *frame
                        .get(pos)
                        .ok_or(ZstdError::UnexpectedEof("rle_block_byte"))?;
                    pos += 1;
                    if out.len() + block_size > self.output_limit {
                        return Err(ZstdError::OutputLimitExceeded {
                            limit: self.output_limit,
                        });
                    }
                    out.resize(out.len() + block_size, byte);
                    stats.rle_blocks += 1;
                }
                // Compressed_Block
                2 => {
                    if block_size > ZSTD_MAX_BLOCK_SIZE {
                        return Err(ZstdError::BlockTooLarge {
                            size: block_size,
                            limit: ZSTD_MAX_BLOCK_SIZE,
                        });
                    }
                    if pos + block_size > frame.len() {
                        return Err(ZstdError::UnexpectedEof("compressed_block"));
                    }
                    let block_data = &frame[pos..pos + block_size];
                    pos += block_size;
                    self.decode_compressed_block(
                        block_data,
                        &mut state,
                        frame_out_start,
                        header.window_size,
                        max_block_uncompressed,
                        out,
                        stats,
                    )?;
                    stats.compressed_blocks += 1;
                }
                // Reserved
                _ => return Err(ZstdError::ReservedBlockType),
            }

            if last_block {
                break;
            }
        }

        let decoded_frame_slice = &out[frame_out_start..];
        if let Some(expected_size) = header.content_size {
            if decoded_frame_slice.len() as u64 != expected_size {
                return Err(ZstdError::ContentSizeMismatch {
                    expected: expected_size,
                    actual: decoded_frame_slice.len() as u64,
                });
            }
        }

        if header.content_checksum {
            if pos + 4 > frame.len() {
                return Err(ZstdError::UnexpectedEof("content_checksum"));
            }
            let expected_ck = u32::from_le_bytes([
                frame[pos],
                frame[pos + 1],
                frame[pos + 2],
                frame[pos + 3],
            ]);
            pos += 4;
            let actual_ck = (xxhash64(decoded_frame_slice, 0) & 0xFFFF_FFFF) as u32;
            if actual_ck != expected_ck {
                return Err(ZstdError::ChecksumMismatch {
                    expected: expected_ck,
                    actual: actual_ck,
                });
            }
            stats.checksums_verified += 1;
        }

        Ok(pos)
    }

    #[allow(clippy::too_many_arguments)]
    fn decode_compressed_block(
        &self,
        block: &[u8],
        state: &mut FrameState,
        frame_out_start: usize,
        window_size: u64,
        max_block_uncompressed: usize,
        out: &mut Vec<u8>,
        stats: &mut ZstdDecodeStats,
    ) -> Result<(), ZstdError> {
        let block_out_start = out.len();

        // 1. Decode Literals Section
        let (literals, lit_consumed) = decode_literals_section(block, state)?;
        let seq_section = &block[lit_consumed..];

        // 2. Decode Sequences Section
        let Some(&b0) = seq_section.first() else {
            return Err(ZstdError::UnexpectedEof("sequences_count"));
        };
        let (num_sequences, mut pos) = if b0 == 0 {
            (0usize, 1usize)
        } else if b0 < 128 {
            (b0 as usize, 1usize)
        } else if b0 < 255 {
            let b1 = *seq_section
                .get(1)
                .ok_or(ZstdError::UnexpectedEof("sequences_count_2"))?;
            ((((b0 - 128) as usize) << 8) + (b1 as usize), 2usize)
        } else {
            if seq_section.len() < 3 {
                return Err(ZstdError::UnexpectedEof("sequences_count_3"));
            }
            let v = u16::from_le_bytes([seq_section[1], seq_section[2]]) as usize + 0x7F00;
            (v, 3usize)
        };

        if num_sequences == 0 {
            if out.len() + literals.len() > self.output_limit {
                return Err(ZstdError::OutputLimitExceeded {
                    limit: self.output_limit,
                });
            }
            out.extend_from_slice(&literals);
            return Ok(());
        }

        let modes = *seq_section
            .get(pos)
            .ok_or(ZstdError::UnexpectedEof("Symbol_Compression_Modes"))?;
        pos += 1;
        if (modes & 0x03) != 0 {
            return Err(ZstdError::ReservedBitSet("Symbol_Compression_Modes"));
        }

        let ll_mode = (modes >> 6) & 0x03;
        let of_mode = (modes >> 4) & 0x03;
        let ml_mode = (modes >> 2) & 0x03;

        let ll_table = resolve_sequence_table(
            ll_mode,
            &seq_section[pos..],
            &mut pos,
            35,
            9,
            &state.ll_table,
            "literals_length",
            FseTable::predefined_literals_length,
        )?;
        let of_table = resolve_sequence_table(
            of_mode,
            &seq_section[pos..],
            &mut pos,
            31,
            8,
            &state.of_table,
            "offset",
            FseTable::predefined_offset,
        )?;
        let ml_table = resolve_sequence_table(
            ml_mode,
            &seq_section[pos..],
            &mut pos,
            52,
            9,
            &state.ml_table,
            "match_length",
            FseTable::predefined_match_length,
        )?;

        state.ll_table = Some(ll_table.clone());
        state.of_table = Some(of_table.clone());
        state.ml_table = Some(ml_table.clone());

        let mut br = BackwardBitReader::new(&seq_section[pos..])?;
        let mut ll_state = br.read_bits(ll_table.accuracy_log())? as usize;
        let mut of_state = br.read_bits(of_table.accuracy_log())? as usize;
        let mut ml_state = br.read_bits(ml_table.accuracy_log())? as usize;

        let mut lit_cursor = 0usize;

        for seq_idx in 0..num_sequences {
            let ll_entry = ll_table.entry(ll_state)?;
            let of_entry = of_table.entry(of_state)?;
            let ml_entry = ml_table.entry(ml_state)?;

            let of_code = of_entry.symbol;
            if of_code > 31 {
                return Err(ZstdError::CorruptSequence(format!(
                    "offset code {of_code} > 31"
                )));
            }
            let ll_code = ll_entry.symbol as usize;
            if ll_code >= LL_TABLE.len() {
                return Err(ZstdError::CorruptSequence(format!(
                    "literals length code {ll_code} out of range"
                )));
            }
            let ml_code = ml_entry.symbol as usize;
            if ml_code >= ML_TABLE.len() {
                return Err(ZstdError::CorruptSequence(format!(
                    "match length code {ml_code} out of range"
                )));
            }

            // RFC 8878 §3.1.1.3.2.1.2: read extra bits in order Offset, Match_Length, Literals_Length
            let of_extra = br.read_bits(of_code)?;
            let offset_value = ((1u64 << of_code) + of_extra as u64) as usize;

            let (ml_base, ml_bits) = ML_TABLE[ml_code];
            let match_len = (ml_base + br.read_bits(ml_bits)?) as usize;

            let (ll_base, ll_bits) = LL_TABLE[ll_code];
            let lit_len = (ll_base + br.read_bits(ll_bits)?) as usize;

            // Update FSE states for next sequence (order: LL, ML, OF)
            if seq_idx + 1 < num_sequences {
                ll_state = ll_entry.baseline as usize + br.read_bits(ll_entry.num_bits)? as usize;
                ml_state = ml_entry.baseline as usize + br.read_bits(ml_entry.num_bits)? as usize;
                of_state = of_entry.baseline as usize + br.read_bits(of_entry.num_bits)? as usize;
            }

            // Resolve repeat offsets per RFC 8878 §3.1.1.5
            let actual_offset = if offset_value > 3 {
                let off = offset_value - 3;
                state.repeat_offsets[2] = state.repeat_offsets[1];
                state.repeat_offsets[1] = state.repeat_offsets[0];
                state.repeat_offsets[0] = off;
                off
            } else if lit_len > 0 {
                let idx = offset_value - 1;
                let off = state.repeat_offsets[idx];
                if idx == 1 {
                    state.repeat_offsets.swap(0, 1);
                } else if idx == 2 {
                    let r2 = state.repeat_offsets[2];
                    state.repeat_offsets[2] = state.repeat_offsets[1];
                    state.repeat_offsets[1] = state.repeat_offsets[0];
                    state.repeat_offsets[0] = r2;
                }
                off
            } else {
                match offset_value {
                    1 => {
                        let off = state.repeat_offsets[1];
                        state.repeat_offsets.swap(0, 1);
                        off
                    }
                    2 => {
                        let off = state.repeat_offsets[2];
                        state.repeat_offsets[2] = state.repeat_offsets[1];
                        state.repeat_offsets[1] = state.repeat_offsets[0];
                        state.repeat_offsets[0] = off;
                        off
                    }
                    3 => {
                        let off = state.repeat_offsets[0]
                            .checked_sub(1)
                            .filter(|&v| v > 0)
                            .ok_or_else(|| {
                                ZstdError::CorruptSequence("repeat offset underflow to 0".into())
                            })?;
                        state.repeat_offsets[2] = state.repeat_offsets[1];
                        state.repeat_offsets[1] = state.repeat_offsets[0];
                        state.repeat_offsets[0] = off;
                        off
                    }
                    _ => unreachable!(),
                }
            };

            // Execute sequence: copy literals, then copy match
            if lit_cursor + lit_len > literals.len() {
                return Err(ZstdError::CorruptSequence(
                    "sequence literals length exceeds literals buffer".into(),
                ));
            }
            if out.len() + lit_len + match_len > self.output_limit {
                return Err(ZstdError::OutputLimitExceeded {
                    limit: self.output_limit,
                });
            }
            out.extend_from_slice(&literals[lit_cursor..lit_cursor + lit_len]);
            lit_cursor += lit_len;

            let frame_produced = out.len() - frame_out_start;
            if actual_offset == 0
                || actual_offset > frame_produced
                || (window_size > 0 && (actual_offset as u64) > window_size)
            {
                return Err(ZstdError::CorruptSequence(format!(
                    "match offset {actual_offset} out of history bounds ({frame_produced})"
                )));
            }

            let copy_start = out.len() - actual_offset;
            out.reserve(match_len);
            for i in 0..match_len {
                let b = out[copy_start + i];
                out.push(b);
            }
            stats.sequences_executed += 1;
        }

        // Append trailing literals after final sequence
        if lit_cursor < literals.len() {
            let tail = &literals[lit_cursor..];
            if out.len() + tail.len() > self.output_limit {
                return Err(ZstdError::OutputLimitExceeded {
                    limit: self.output_limit,
                });
            }
            out.extend_from_slice(tail);
        }

        let block_produced = out.len() - block_out_start;
        if block_produced > max_block_uncompressed {
            return Err(ZstdError::BlockTooLarge {
                size: block_produced,
                limit: max_block_uncompressed,
            });
        }

        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_sequence_table<F>(
    mode: u8,
    slice: &[u8],
    pos: &mut usize,
    max_symbol: usize,
    max_accuracy_log: u8,
    previous: &Option<FseTable>,
    name: &'static str,
    predefined: F,
) -> Result<FseTable, ZstdError>
where
    F: FnOnce() -> Result<FseTable, ZstdError>,
{
    match mode {
        // Predefined_Mode
        0 => predefined(),
        // RLE_Mode
        1 => {
            let sym = *slice
                .first()
                .ok_or(ZstdError::UnexpectedEof("rle_fse_symbol"))?;
            if (sym as usize) > max_symbol {
                return Err(ZstdError::InvalidFseTable(format!(
                    "RLE symbol {sym} exceeds max {max_symbol} for {name}"
                )));
            }
            *pos += 1;
            Ok(FseTable::from_rle(sym))
        }
        // FSE_Compressed_Mode
        2 => {
            let (table, consumed) = FseTable::decode_header(slice, max_symbol, max_accuracy_log)?;
            *pos += consumed;
            Ok(table)
        }
        // Repeat_Mode
        3 => previous
            .clone()
            .ok_or(ZstdError::MissingRepeatFseTable(name)),
        _ => unreachable!(),
    }
}

/// Decodes the RFC 8878 §3.1.1.3.1 Literals Section of a Compressed Block.
fn decode_literals_section(
    block: &[u8],
    state: &mut FrameState,
) -> Result<(Vec<u8>, usize), ZstdError> {
    let b0 = *block
        .first()
        .ok_or(ZstdError::UnexpectedEof("literals_header"))?;
    let lit_type = b0 & 0x03;
    let size_format = (b0 >> 2) & 0x03;

    match lit_type {
        // Raw_Literals_Block or RLE_Literals_Block
        0 | 1 => {
            let (regen_size, hdr_len) = match size_format {
                0 | 2 => ((b0 >> 3) as usize, 1usize),
                1 => {
                    let b1 = *block
                        .get(1)
                        .ok_or(ZstdError::UnexpectedEof("literals_size_2"))?;
                    (((b0 >> 4) as usize) | ((b1 as usize) << 4), 2usize)
                }
                3 => {
                    if block.len() < 3 {
                        return Err(ZstdError::UnexpectedEof("literals_size_3"));
                    }
                    let val = ((b0 >> 4) as usize)
                        | ((block[1] as usize) << 4)
                        | ((block[2] as usize) << 12);
                    (val, 3usize)
                }
                _ => unreachable!(),
            };

            if lit_type == 0 {
                if hdr_len + regen_size > block.len() {
                    return Err(ZstdError::UnexpectedEof("raw_literals_payload"));
                }
                Ok((
                    block[hdr_len..hdr_len + regen_size].to_vec(),
                    hdr_len + regen_size,
                ))
            } else {
                let byte = *block
                    .get(hdr_len)
                    .ok_or(ZstdError::UnexpectedEof("rle_literal_byte"))?;
                Ok((vec![byte; regen_size], hdr_len + 1))
            }
        }
        // Compressed_Literals_Block (2) or Treeless_Literals_Block (3)
        2 | 3 => {
            let (num_streams, regen_size, comp_size, hdr_len) = match size_format {
                0 | 1 => {
                    if block.len() < 3 {
                        return Err(ZstdError::UnexpectedEof("compressed_literals_hdr_3"));
                    }
                    let v = (b0 as u32) | ((block[1] as u32) << 8) | ((block[2] as u32) << 16);
                    let regen = ((v >> 4) & 0x3FF) as usize;
                    let comp = ((v >> 14) & 0x3FF) as usize;
                    let streams = if size_format == 0 { 1usize } else { 4usize };
                    (streams, regen, comp, 3usize)
                }
                2 => {
                    if block.len() < 4 {
                        return Err(ZstdError::UnexpectedEof("compressed_literals_hdr_4"));
                    }
                    let v = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
                    let regen = ((v >> 4) & 0x3FFF) as usize;
                    let comp = ((v >> 18) & 0x3FFF) as usize;
                    (4usize, regen, comp, 4usize)
                }
                3 => {
                    if block.len() < 5 {
                        return Err(ZstdError::UnexpectedEof("compressed_literals_hdr_5"));
                    }
                    let v = (block[0] as u64)
                        | ((block[1] as u64) << 8)
                        | ((block[2] as u64) << 16)
                        | ((block[3] as u64) << 24)
                        | ((block[4] as u64) << 32);
                    let regen = ((v >> 4) & 0x3FFFF) as usize;
                    let comp = ((v >> 22) & 0x3FFFF) as usize;
                    (4usize, regen, comp, 5usize)
                }
                _ => unreachable!(),
            };

            if hdr_len + comp_size > block.len() {
                return Err(ZstdError::UnexpectedEof("compressed_literals_payload"));
            }
            let payload = &block[hdr_len..hdr_len + comp_size];

            let (huff_table, stream_data) = if lit_type == 2 {
                let (tbl, tree_len) = ZstdHuffmanTable::decode_header(payload)?;
                state.huffman_table = Some(tbl.clone());
                (tbl, &payload[tree_len..])
            } else {
                let tbl = state
                    .huffman_table
                    .clone()
                    .ok_or(ZstdError::MissingHuffmanTable)?;
                (tbl, payload)
            };

            let mut literals = Vec::with_capacity(regen_size);
            if num_streams == 1 {
                huff_table.decode_stream(stream_data, Some(regen_size), &mut literals)?;
            } else {
                // 4-stream layout: 6-byte jump table (3 x u16 LE)
                if stream_data.len() < 6 {
                    return Err(ZstdError::UnexpectedEof("huffman_4stream_jump_table"));
                }
                let s1 = u16::from_le_bytes([stream_data[0], stream_data[1]]) as usize;
                let s2 = u16::from_le_bytes([stream_data[2], stream_data[3]]) as usize;
                let s3 = u16::from_le_bytes([stream_data[4], stream_data[5]]) as usize;
                let streams_body = &stream_data[6..];
                if s1 + s2 + s3 > streams_body.len() {
                    return Err(ZstdError::UnexpectedEof("huffman_4stream_lengths"));
                }
                let p1 = &streams_body[..s1];
                let p2 = &streams_body[s1..s1 + s2];
                let p3 = &streams_body[s1 + s2..s1 + s2 + s3];
                let p4 = &streams_body[s1 + s2 + s3..];

                let chunk_len = (regen_size + 3) / 4;
                let last_len = regen_size.saturating_sub(chunk_len * 3);
                huff_table.decode_stream(p1, Some(chunk_len), &mut literals)?;
                huff_table.decode_stream(p2, Some(chunk_len), &mut literals)?;
                huff_table.decode_stream(p3, Some(chunk_len), &mut literals)?;
                huff_table.decode_stream(p4, Some(last_len), &mut literals)?;
            }

            Ok((literals, hdr_len + comp_size))
        }
        _ => unreachable!(),
    }
}

/// Convenience entry point wired into `nirvana_net::client::decode_body`.
pub fn decode_zstd(data: &[u8], limit: usize) -> Result<Vec<u8>, ZstdError> {
    ZstdDecoder::new(limit).decode(data)
}

// ============================================================================
// SECTION 12: RFC 8878 ZSTD FRAME BUILDER & LZ77 COMPRESSOR (G-11)
// ============================================================================

/// A single `(literals_len, offset_value, match_len)` sequence for [`ZstdFrameBuilder`].
///
/// `offset_value` follows RFC 8878 §3.1.1.5:
/// - `1..=3` reference repeat offsets `[1, 4, 8]`,
/// - `>= 4` represents a literal distance of `offset_value - 3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZstdSequence {
    pub lit_len: u32,
    pub offset_value: u32,
    pub match_len: u32,
}

/// Encodes a Literals Length value into `(code, extra_val, extra_bits)`.
fn encode_ll_code(lit_len: u32) -> Result<(u8, u32, u8), ZstdError> {
    for (code, &(base, bits)) in LL_TABLE.iter().enumerate() {
        let max_v = base + ((1u32 << bits) - 1);
        if lit_len >= base && lit_len <= max_v {
            return Ok((code as u8, lit_len - base, bits));
        }
    }
    Err(ZstdError::CorruptSequence(format!(
        "literals length {lit_len} out of RFC 8878 range"
    )))
}

/// Encodes a Match Length value (`>= 3`) into `(code, extra_val, extra_bits)`.
fn encode_ml_code(match_len: u32) -> Result<(u8, u32, u8), ZstdError> {
    for (code, &(base, bits)) in ML_TABLE.iter().enumerate() {
        let max_v = base + ((1u32 << bits) - 1);
        if match_len >= base && match_len <= max_v {
            return Ok((code as u8, match_len - base, bits));
        }
    }
    Err(ZstdError::CorruptSequence(format!(
        "match length {match_len} out of RFC 8878 range"
    )))
}

/// Encodes an `offset_value` (`>= 1`) into `(of_code, extra_val, of_code_bits)`.
fn encode_of_code(offset_value: u32) -> Result<(u8, u32, u8), ZstdError> {
    if offset_value == 0 {
        return Err(ZstdError::CorruptSequence("offset_value cannot be 0".into()));
    }
    let of_code = (31 - offset_value.leading_zeros()) as u8;
    let extra = offset_value - (1u32 << of_code);
    Ok((of_code, extra, of_code))
}

/// Internal block representation accumulated inside [`ZstdFrameBuilder`].
enum BuiltBlock {
    Raw(Vec<u8>),
    Rle { byte: u8, count: usize },
    Compressed { payload: Vec<u8>, decoded_bytes: Vec<u8> },
}

/// Builder for valid RFC 8878 Zstandard frames (Raw, RLE, Compressed with Predefined FSE
/// & Huffman/Raw/RLE literals, optional `xxHash64` checksum, and skippable frames).
#[derive(Debug, Default)]
pub struct ZstdFrameBuilder {
    include_checksum: bool,
    single_segment: bool,
    include_content_size: bool,
    window_descriptor: u8,
    blocks: Vec<BuiltBlock>,
}

impl fmt::Debug for BuiltBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Raw(v) => write!(f, "Raw({} bytes)", v.len()),
            Self::Rle { byte, count } => write!(f, "Rle(0x{byte:02X} x {count})"),
            Self::Compressed { payload, .. } => write!(f, "Compressed({} bytes)", payload.len()),
        }
    }
}

impl ZstdFrameBuilder {
    /// Creates a new `ZstdFrameBuilder` with default 1 MiB window and checksum enabled.
    pub fn new() -> Self {
        Self {
            include_checksum: true,
            single_segment: true,
            include_content_size: true,
            window_descriptor: 0x50, // exponent = 10 -> 1 << 20 = 1 MiB
            blocks: Vec::new(),
        }
    }

    /// Enables or disables the trailing 32-bit `xxHash64` content checksum.
    pub fn with_checksum(mut self, enabled: bool) -> Self {
        self.include_checksum = enabled;
        self
    }

    /// Enables or disables `Single_Segment_Flag`.
    pub fn with_single_segment(mut self, enabled: bool) -> Self {
        self.single_segment = enabled;
        self
    }

    /// Enables or disables writing `Frame_Content_Size` in the header.
    pub fn with_content_size(mut self, enabled: bool) -> Self {
        self.include_content_size = enabled;
        self
    }

    /// Appends a Raw block (splits automatically if `data.len() > 128 KiB`).
    pub fn add_raw_block(&mut self, data: &[u8]) -> &mut Self {
        if data.is_empty() {
            self.blocks.push(BuiltBlock::Raw(Vec::new()));
            return self;
        }
        for chunk in data.chunks(ZSTD_MAX_BLOCK_SIZE) {
            self.blocks.push(BuiltBlock::Raw(chunk.to_vec()));
        }
        self
    }

    /// Appends an RLE block repeating `byte` `count` times.
    pub fn add_rle_block(&mut self, byte: u8, mut count: usize) -> &mut Self {
        while count > 0 {
            let chunk = count.min(ZSTD_MAX_BLOCK_SIZE);
            self.blocks.push(BuiltBlock::Rle { byte, count: chunk });
            count -= chunk;
        }
        self
    }

    /// Appends a valid RFC 8878 Compressed block with optional Huffman literal compression
    /// and Predefined-FSE sequence encoding.
    pub fn add_compressed_block(
        &mut self,
        literals: &[u8],
        sequences: &[ZstdSequence],
        expected_decoded: &[u8],
        compress_literals_huffman: bool,
    ) -> Result<&mut Self, ZstdError> {
        let mut payload = Vec::new();

        // 1. Literals section
        let encoded_huff = if compress_literals_huffman && literals.len() >= 16 {
            try_encode_huffman_literals(literals)
        } else {
            None
        };

        if let Some(huff_section) = encoded_huff {
            payload.extend_from_slice(&huff_section);
        } else {
            encode_raw_literals_section(literals, &mut payload);
        }

        // 2. Sequences section
        let n = sequences.len();
        if n == 0 {
            payload.push(0);
        } else {
            if n < 128 {
                payload.push(n as u8);
            } else if n < 32_512 {
                payload.push(((n >> 8) as u8) + 128);
                payload.push((n & 0xFF) as u8);
            } else {
                payload.push(255);
                let adj = (n - 0x7F00) as u16;
                payload.extend_from_slice(&adj.to_le_bytes());
            }

            // Use Predefined_Mode (0) for LL, OF, ML -> Symbol_Compression_Modes = 0x00
            payload.push(0x00);

            let ll_table = FseTable::predefined_literals_length()?;
            let of_table = FseTable::predefined_offset()?;
            let ml_table = FseTable::predefined_match_length()?;

            let mut ll_codes = Vec::with_capacity(n);
            let mut of_codes = Vec::with_capacity(n);
            let mut ml_codes = Vec::with_capacity(n);
            let mut extras = Vec::with_capacity(n);

            for seq in sequences {
                let (llc, ll_ex, ll_nb) = encode_ll_code(seq.lit_len)?;
                let (ofc, of_ex, of_nb) = encode_of_code(seq.offset_value)?;
                let (mlc, ml_ex, ml_nb) = encode_ml_code(seq.match_len)?;
                ll_codes.push(llc);
                of_codes.push(ofc);
                ml_codes.push(mlc);
                extras.push(((of_ex, of_nb), (ml_ex, ml_nb), (ll_ex, ll_nb)));
            }

            let (ll_init, ll_trans) = ll_table.encode_symbols(&ll_codes)?;
            let (of_init, of_trans) = of_table.encode_symbols(&of_codes)?;
            let (ml_init, ml_trans) = ml_table.encode_symbols(&ml_codes)?;

            let mut bw = BackwardBitWriter::new();
            // Initial states in exact RFC 8878 decoding order: LL, OF, ML
            bw.push(ll_init, ll_table.accuracy_log());
            bw.push(of_init, of_table.accuracy_log());
            bw.push(ml_init, ml_table.accuracy_log());

            for i in 0..n {
                let ((of_ex, of_nb), (ml_ex, ml_nb), (ll_ex, ll_nb)) = extras[i];
                bw.push(of_ex, of_nb);
                bw.push(ml_ex, ml_nb);
                bw.push(ll_ex, ll_nb);
                if i + 1 < n {
                    // State updates in exact RFC 8878 decoding order: LL, ML, OF
                    bw.push(ll_trans[i].0, ll_trans[i].1);
                    bw.push(ml_trans[i].0, ml_trans[i].1);
                    bw.push(of_trans[i].0, of_trans[i].1);
                }
            }

            payload.extend_from_slice(&bw.finish());
        }

        self.blocks.push(BuiltBlock::Compressed {
            payload,
            decoded_bytes: expected_decoded.to_vec(),
        });
        Ok(self)
    }

    /// Serializes a standalone RFC 8878 skippable frame (`magic_nibble` in `0..=15`).
    pub fn build_skippable_frame(magic_nibble: u8, payload: &[u8]) -> Vec<u8> {
        let magic = ZSTD_SKIPPABLE_MAGIC_START + (magic_nibble & 0x0F) as u32;
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&magic.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    /// Finalizes and returns the complete RFC 8878 Zstandard frame bytes.
    pub fn finish(&self) -> Vec<u8> {
        // Reconstruct total uncompressed bytes for content size & xxHash64 checksum
        let mut total_uncompressed = Vec::new();
        for blk in &self.blocks {
            match blk {
                BuiltBlock::Raw(v) => total_uncompressed.extend_from_slice(v),
                BuiltBlock::Rle { byte, count } => {
                    total_uncompressed.resize(total_uncompressed.len() + count, *byte);
                }
                BuiltBlock::Compressed { decoded_bytes, .. } => {
                    total_uncompressed.extend_from_slice(decoded_bytes);
                }
            }
        }

        let content_len = total_uncompressed.len() as u64;
        let single_seg = self.single_segment;
        let write_fcs = self.include_content_size || single_seg;

        let fcs_flag: u8 = if !write_fcs {
            0
        } else if single_seg && content_len <= 255 {
            0
        } else if (256..=65_791).contains(&content_len) {
            1
        } else if content_len <= u32::MAX as u64 {
            2
        } else {
            3
        };

        let mut fhd: u8 = fcs_flag << 6;
        if single_seg {
            fhd |= 0x20;
        }
        if self.include_checksum {
            fhd |= 0x04;
        }

        let mut out = Vec::with_capacity(64 + total_uncompressed.len());
        out.extend_from_slice(&ZSTD_MAGIC.to_le_bytes());
        out.push(fhd);

        if !single_seg {
            out.push(self.window_descriptor);
        }

        if write_fcs {
            match (fcs_flag, single_seg) {
                (0, true) => out.push(content_len as u8),
                (1, _) => out.extend_from_slice(&((content_len - 256) as u16).to_le_bytes()),
                (2, _) => out.extend_from_slice(&(content_len as u32).to_le_bytes()),
                (3, _) => out.extend_from_slice(&content_len.to_le_bytes()),
                _ => {}
            }
        }

        if self.blocks.is_empty() {
            // Empty frame still requires a single last Raw block of size 0.
            let bh: u32 = 1; // last=1, type=0 (Raw), size=0
            out.push((bh & 0xFF) as u8);
            out.push(((bh >> 8) & 0xFF) as u8);
            out.push(((bh >> 16) & 0xFF) as u8);
        } else {
            let last_idx = self.blocks.len() - 1;
            for (idx, blk) in self.blocks.iter().enumerate() {
                let last_flag: u32 = if idx == last_idx { 1 } else { 0 };
                match blk {
                    BuiltBlock::Raw(data) => {
                        let bh = last_flag | ((data.len() as u32) << 3);
                        out.push((bh & 0xFF) as u8);
                        out.push(((bh >> 8) & 0xFF) as u8);
                        out.push(((bh >> 16) & 0xFF) as u8);
                        out.extend_from_slice(data);
                    }
                    BuiltBlock::Rle { byte, count } => {
                        let bh = last_flag | (1 << 1) | ((*count as u32) << 3);
                        out.push((bh & 0xFF) as u8);
                        out.push(((bh >> 8) & 0xFF) as u8);
                        out.push(((bh >> 16) & 0xFF) as u8);
                        out.push(*byte);
                    }
                    BuiltBlock::Compressed { payload, .. } => {
                        let bh = last_flag | (2 << 1) | ((payload.len() as u32) << 3);
                        out.push((bh & 0xFF) as u8);
                        out.push(((bh >> 8) & 0xFF) as u8);
                        out.push(((bh >> 16) & 0xFF) as u8);
                        out.extend_from_slice(payload);
                    }
                }
            }
        }

        if self.include_checksum {
            let ck = (xxhash64(&total_uncompressed, 0) & 0xFFFF_FFFF) as u32;
            out.extend_from_slice(&ck.to_le_bytes());
        }

        out
    }
}

/// Encodes raw literals with the shortest RFC 8878 1-, 2-, or 3-byte header.
fn encode_raw_literals_section(literals: &[u8], out: &mut Vec<u8>) {
    let n = literals.len();
    if n < 32 {
        // size_format = 0 (1 byte): bits 7..3 = regen_size, bits 3..2 = 0, bits 1..0 = 0
        out.push((n as u8) << 3);
    } else if n < 4096 {
        // size_format = 1 (2 bytes)
        let b0 = ((n & 0x0F) as u8) << 4 | (1 << 2);
        let b1 = (n >> 4) as u8;
        out.push(b0);
        out.push(b1);
    } else {
        // size_format = 3 (3 bytes)
        let b0 = ((n & 0x0F) as u8) << 4 | (3 << 2);
        let b1 = ((n >> 4) & 0xFF) as u8;
        let b2 = ((n >> 12) & 0xFF) as u8;
        out.push(b0);
        out.push(b1);
        out.push(b2);
    }
    out.extend_from_slice(literals);
}

/// Attempts to encode `literals` as a 1-stream Huffman Compressed Literals Section (size_format=0).
fn try_encode_huffman_literals(literals: &[u8]) -> Option<Vec<u8>> {
    if literals.len() >= 1024 {
        return None;
    }
    let table = ZstdHuffmanTable::build_for_literals(literals).ok()?;
    let tree_hdr = table.encode_direct_header().ok()?;
    let stream = table.encode_stream(literals).ok()?;
    let comp_size = tree_hdr.len() + stream.len();
    if comp_size >= 1024 || comp_size >= literals.len() {
        return None;
    }
    // 3-byte header: lit_type=2 (bits 1..0), size_format=0 (bits 3..2), regen_size (10 bits), comp_size (10 bits)
    let hdr_val: u32 = 2 | ((literals.len() as u32) << 4) | ((comp_size as u32) << 14);
    let mut out = Vec::with_capacity(3 + comp_size);
    out.push((hdr_val & 0xFF) as u8);
    out.push(((hdr_val >> 8) & 0xFF) as u8);
    out.push(((hdr_val >> 16) & 0xFF) as u8);
    out.extend_from_slice(&tree_hdr);
    out.extend_from_slice(&stream);
    Some(out)
}

/// Compresses arbitrary input bytes into a valid RFC 8878 Zstandard frame using LZ77
/// hash-table matching, Predefined-FSE sequences, optional Huffman literals, and an
/// `xxHash64` content checksum.
pub fn compress_zstd(input: &[u8], with_checksum: bool) -> Result<Vec<u8>, ZstdError> {
    let mut builder = ZstdFrameBuilder::new().with_checksum(with_checksum);
    if input.is_empty() {
        return Ok(builder.finish());
    }

    // Check if the entire input is a single repeated byte (use RLE block).
    if input.len() >= 4 && input.iter().all(|&b| b == input[0]) {
        builder.add_rle_block(input[0], input.len());
        return Ok(builder.finish());
    }

    // Process in 64 KiB blocks so offsets stay within the block window cleanly.
    for chunk in input.chunks(64 * 1024) {
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut hash_table: BTreeMap<[u8; 4], usize> = BTreeMap::new();
        let mut repeat_offsets = [1usize, 4, 8];

        let mut anchor = 0usize;
        let mut pos = 0usize;

        while pos + 4 <= chunk.len() {
            let key: [u8; 4] = [chunk[pos], chunk[pos + 1], chunk[pos + 2], chunk[pos + 3]];
            if let Some(&prev) = hash_table.get(&key) {
                let dist = pos - prev;
                if dist > 0 && dist <= 65_535 {
                    let mut mlen = 4usize;
                    while pos + mlen < chunk.len()
                        && mlen < 1024
                        && chunk[prev + mlen] == chunk[pos + mlen]
                    {
                        mlen += 1;
                    }
                    let lit_len = pos - anchor;
                    literals.extend_from_slice(&chunk[anchor..pos]);

                    // Encode as repeat offset if it matches `repeat_offsets`
                    let offset_value = if lit_len > 0 && dist == repeat_offsets[0] {
                        1u32
                    } else if lit_len > 0 && dist == repeat_offsets[1] {
                        repeat_offsets.swap(0, 1);
                        2u32
                    } else if lit_len > 0 && dist == repeat_offsets[2] {
                        let r2 = repeat_offsets[2];
                        repeat_offsets[2] = repeat_offsets[1];
                        repeat_offsets[1] = repeat_offsets[0];
                        repeat_offsets[0] = r2;
                        3u32
                    } else {
                        repeat_offsets[2] = repeat_offsets[1];
                        repeat_offsets[1] = repeat_offsets[0];
                        repeat_offsets[0] = dist;
                        (dist + 3) as u32
                    };

                    sequences.push(ZstdSequence {
                        lit_len: lit_len as u32,
                        offset_value,
                        match_len: mlen as u32,
                    });

                    hash_table.insert(key, pos);
                    pos += mlen;
                    anchor = pos;
                    continue;
                }
            }
            hash_table.insert(key, pos);
            pos += 1;
        }

        if anchor < chunk.len() {
            literals.extend_from_slice(&chunk[anchor..]);
        }

        if sequences.is_empty() {
            builder.add_raw_block(chunk);
        } else {
            builder.add_compressed_block(&literals, &sequences, chunk, true)?;
        }
    }

    Ok(builder.finish())
}
