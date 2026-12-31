//! High-Throughput Privacy Shield Engine for Nirvana Browser.
//!
//! Provides Brave/Chrome-grade content blocking and anti-tracking defenses:
//! - Indexed multi-token & 256-bit blocked Bloom-filter rule compiler (`ShieldFilterEngine`)
//! - EasyList / uBlock Origin / AdGuard rule syntax (`||domain^`, `$script`, `$third-party`,
//!   `$important`, `$badfilter`, `@@` exceptions, `$csp=`, `$header=`, `$denyallow=`)
//! - Procedural CSS filters (`:has()`, `:has-text()`, `:upward()`, `:matches-css()`, `:not()`,
//!   `:min-text-length()`, `:matches-attr()`, `:matches-path()`, `:style()`, `:remove()`)
//! - `$removeparam` query-parameter tracker stripper (90+ built-in tracking params + regex/exact)
//! - `$redirect=` surrogate resource registry (`noop.js`, GA/GTM/FB/IMA stubs, `1x1.gif`, `2x2.png`)
//! - CNAME uncloaking (`CnameUncloaker`) & stateful bounce-tracking mitigation (`BounceTrackingDefender`)
//! - Deterministic origin-salted Faraday anti-fingerprinting (`FingerprintDefense`, Canvas 2D,
//!   WebAudio, WebGL, Navigator/Screen bucketing, and system-font enumeration allowlisting)
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`), zero external crate dependencies.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

// ============================================================================
// 1. Cryptographic-Grade Hashing, Deterministic PRNG & Base64 Utilities
// ============================================================================

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

/// Computes a fast 64-bit FNV-1a hash over raw bytes.
#[inline]
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Computes a fast 64-bit FNV-1a hash normalized to ASCII lowercase.
#[inline]
pub fn fnv1a_64_lower(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b.to_ascii_lowercase());
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Pure-Rust keyed SipHash-2-4 implementation for deterministic origin-salted seeds
/// and Bloom-filter double hashing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SipHash24 {
    k0: u64,
    k1: u64,
}

impl SipHash24 {
    /// Creates a new SipHash-2-4 hasher from two 64-bit keys.
    #[inline]
    pub const fn new(k0: u64, k1: u64) -> Self {
        Self { k0, k1 }
    }

    /// Creates a SipHash-2-4 instance from a 16-byte key slice.
    pub fn from_key_bytes(key: &[u8; 16]) -> Self {
        let mut lo = [0u8; 8];
        let mut hi = [0u8; 8];
        lo.copy_from_slice(&key[0..8]);
        hi.copy_from_slice(&key[8..16]);
        Self {
            k0: u64::from_le_bytes(lo),
            k1: u64::from_le_bytes(hi),
        }
    }

    /// Hashes an arbitrary byte slice into a 64-bit digest.
    pub fn hash_bytes(&self, data: &[u8]) -> u64 {
        let mut v0 = self.k0 ^ 0x736f_6d65_7073_6575;
        let mut v1 = self.k1 ^ 0x646f_7261_6e64_6f6d;
        let mut v2 = self.k0 ^ 0x6c79_6765_6e65_7261;
        let mut v3 = self.k1 ^ 0x7465_6462_7974_6573;

        let len = data.len();
        let blocks = len / 8;
        for i in 0..blocks {
            let offset = i * 8;
            let mut buf = [0u8; 8];
            buf.copy_from_slice(&data[offset..offset + 8]);
            let m = u64::from_le_bytes(buf);
            v3 ^= m;
            Self::sipround(&mut v0, &mut v1, &mut v2, &mut v3);
            Self::sipround(&mut v0, &mut v1, &mut v2, &mut v3);
            v0 ^= m;
        }

        let tail_start = blocks * 8;
        let mut b = ((len as u64) & 0xff) << 56;
        let rem = len - tail_start;
        for idx in 0..rem {
            b |= u64::from(data[tail_start + idx]) << (idx * 8);
        }

        v3 ^= b;
        Self::sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        Self::sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= b;

        v2 ^= 0xff;
        Self::sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        Self::sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        Self::sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        Self::sipround(&mut v0, &mut v1, &mut v2, &mut v3);

        v0 ^ v1 ^ v2 ^ v3
    }

    /// Derives a 64-bit hash from multiple labeled byte components with length framing.
    pub fn hash_labeled_parts(&self, parts: &[&[u8]]) -> u64 {
        let mut buf = Vec::with_capacity(64);
        for part in parts {
            let len_bytes = (part.len() as u64).to_le_bytes();
            buf.extend_from_slice(&len_bytes);
            buf.extend_from_slice(part);
        }
        self.hash_bytes(&buf)
    }

    #[inline]
    fn sipround(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
        *v0 = v0.wrapping_add(*v1);
        *v1 = v1.rotate_left(13);
        *v1 ^= *v0;
        *v0 = v0.rotate_left(32);
        *v2 = v2.wrapping_add(*v3);
        *v3 = v3.rotate_left(16);
        *v3 ^= *v2;
        *v0 = v0.wrapping_add(*v3);
        *v3 = v3.rotate_left(21);
        *v3 ^= *v0;
        *v2 = v2.wrapping_add(*v1);
        *v1 = v1.rotate_left(17);
        *v1 ^= *v2;
        *v2 = v2.rotate_left(32);
    }
}

/// SplitMix64 state expansion generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// Initializes SplitMix64 with an arbitrary 64-bit seed.
    #[inline]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Produces the next uniformly distributed 64-bit integer.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// Deterministic Xoshiro256++ PRNG used for Faraday fingerprint perturbations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Xoshiro256PlusPlus {
    s: [u64; 4],
}

impl Xoshiro256PlusPlus {
    /// Seeds Xoshiro256++ from a 64-bit seed via SplitMix64.
    pub fn from_seed(seed: u64) -> Self {
        let mut sm = SplitMix64::new(seed ^ 0x243f_6a88_85a3_08d3);
        let mut s = [0u64; 4];
        for slot in &mut s {
            *slot = sm.next_u64();
        }
        if s == [0, 0, 0, 0] {
            s[0] = 0x9e37_79b9_7f4a_7c15;
        }
        Self { s }
    }

    /// Generates the next 64-bit pseudorandom integer.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let result = (self.s[0].wrapping_add(self.s[3]))
            .rotate_left(23)
            .wrapping_add(self.s[0]);
        let t = self.s[1] << 17;

        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];

        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);

        result
    }

    /// Generates a unit-interval `f64` in `[0.0, 1.0)`.
    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        let upper_53 = self.next_u64() >> 11;
        (upper_53 as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    /// Generates a signed unit-interval `f64` in `[-1.0, 1.0)`.
    #[inline]
    pub fn next_signed_f64(&mut self) -> f64 {
        self.next_f64() * 2.0 - 1.0
    }

    /// Generates a bounded integer in `0..bound`.
    #[inline]
    pub fn next_bounded(&mut self, bound: u64) -> u64 {
        if bound <= 1 {
            return 0;
        }
        self.next_u64() % bound
    }
}

/// Pure-Rust standard Base64 encoder for surrogate `data:` URIs.
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    if input.is_empty() {
        return String::new();
    }
    let out_len = input.len().div_ceil(3) * 4;
    let mut out = Vec::with_capacity(out_len);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };
        let triple = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);

        out.push(TABLE[((triple >> 18) & 0x3f) as usize]);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize]);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize]);
        } else {
            out.push(b'=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize]);
        } else {
            out.push(b'=');
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

// ============================================================================
// 2. Public Suffix Matcher, Host Normalization, Trie & URL View
// ============================================================================

/// Normalizes a hostname by trimming whitespace, brackets (IPv6), trailing dots,
/// and converting ASCII uppercase letters to lowercase.
pub fn normalize_hostname(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('.');
    let without_brackets = if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() > 2
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    without_brackets.to_ascii_lowercase()
}

/// Returns `true` if `host` equals `domain` or is a strict subdomain of `domain`.
#[inline]
pub fn host_is_sub_or_equal(host: &str, domain: &str) -> bool {
    if host.is_empty() || domain.is_empty() {
        return false;
    }
    if host == domain {
        return true;
    }
    host.len() > domain.len()
        && host.ends_with(domain)
        && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
}

/// Checks if a normalized hostname string represents an IPv4 or IPv6 literal.
pub fn is_ip_literal(host: &str) -> bool {
    if host.contains(':') {
        return host.bytes().all(|b| b.is_ascii_hexdigit() || b == b':');
    }
    let mut parts = host.split('.');
    let mut count = 0usize;
    for part in &mut parts {
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        if part.parse::<u8>().is_err() {
            return false;
        }
        count += 1;
    }
    count == 4
}

/// Embedded Public Suffix / eTLD+1 matcher covering country-code multi-label TLDs,
/// standard multi-label registry suffixes, and common platform hosting suffixes.
#[derive(Debug, Clone)]
pub struct PublicSuffixMatcher {
    multi_label_suffixes: HashSet<&'static str>,
}

impl Default for PublicSuffixMatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl PublicSuffixMatcher {
    /// Constructs a `PublicSuffixMatcher` populated with multi-label public suffixes.
    pub fn new() -> Self {
        const SUFFIXES: &[&str] = &[
            // UK / Australia / NZ / JP / KR / CN / TW / HK / SG / IN / BR / ZA / IL / TR
            "co.uk", "org.uk", "gov.uk", "ac.uk", "net.uk", "me.uk", "ltd.uk", "plc.uk",
            "sch.uk", "mod.uk", "nhs.uk", "police.uk",
            "com.au", "net.au", "org.au", "edu.au", "gov.au", "asn.au", "id.au",
            "co.nz", "net.nz", "org.nz", "govt.nz", "ac.nz", "geek.nz", "kiwi.nz",
            "co.jp", "ne.jp", "or.jp", "ac.jp", "go.jp", "ad.jp", "ed.jp", "gr.jp", "lg.jp",
            "co.kr", "ne.kr", "or.kr", "re.kr", "pe.kr", "go.kr", "ac.kr",
            "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn", "ac.cn",
            "com.tw", "net.tw", "org.tw", "edu.tw", "gov.tw", "idv.tw",
            "com.hk", "net.hk", "org.hk", "edu.hk", "gov.hk", "idv.hk",
            "com.sg", "net.sg", "org.sg", "edu.sg", "gov.sg", "per.sg",
            "co.in", "net.in", "org.in", "firm.in", "gen.in", "ind.in", "ac.in", "edu.in", "gov.in",
            "com.br", "net.br", "org.br", "gov.br", "edu.br", "mil.br", "art.br", "tv.br",
            "co.za", "org.za", "net.za", "gov.za", "ac.za", "web.za",
            "co.il", "org.il", "net.il", "ac.il", "gov.il", "muni.il",
            "com.tr", "net.tr", "org.tr", "biz.tr", "info.tr", "gen.tr", "web.tr", "gov.tr", "edu.tr",
            // Europe / Americas / Asia / Africa
            "com.mx", "org.mx", "net.mx", "edu.mx", "gob.mx",
            "com.ar", "org.ar", "net.ar", "gob.ar", "edu.ar",
            "com.co", "org.co", "net.co", "gov.co", "edu.co",
            "com.pe", "org.pe", "net.pe", "gob.pe", "edu.pe",
            "com.ve", "org.ve", "net.ve", "gob.ve", "edu.ve",
            "com.ec", "org.ec", "net.ec", "gob.ec", "edu.ec",
            "com.uy", "org.uy", "net.uy", "gub.uy", "edu.uy",
            "com.py", "org.py", "net.py", "gov.py", "edu.py",
            "com.bo", "org.bo", "net.bo", "gob.bo", "edu.bo",
            "com.ua", "org.ua", "net.ua", "kiev.ua", "in.ua", "gov.ua", "edu.ua",
            "com.pl", "net.pl", "org.pl", "info.pl", "waw.pl", "gov.pl", "edu.pl",
            "co.id", "or.id", "ac.id", "go.id", "web.id", "my.id", "sch.id",
            "com.my", "net.my", "org.my", "gov.my", "edu.my",
            "co.th", "in.th", "or.th", "ac.th", "go.th", "net.th",
            "com.vn", "net.vn", "org.vn", "edu.vn", "gov.vn",
            "com.ph", "net.ph", "org.ph", "gov.ph", "edu.ph",
            "com.pk", "net.pk", "org.pk", "edu.pk", "gov.pk",
            "com.bd", "net.bd", "org.bd", "edu.bd", "gov.bd",
            "com.eg", "net.eg", "org.eg", "edu.eg", "gov.eg",
            "com.sa", "net.sa", "org.sa", "edu.sa", "gov.sa",
            "com.ng", "net.ng", "org.ng", "edu.ng", "gov.ng",
            "co.ke", "or.ke", "ne.ke", "go.ke", "ac.ke",
            "co.tz", "or.tz", "ne.tz", "go.tz", "ac.tz",
            "co.ug", "or.ug", "ne.ug", "go.ug", "ac.ug",
            "com.gh", "org.gh", "edu.gh", "gov.gh",
            "co.ma", "net.ma", "org.ma", "ac.ma", "gov.ma",
            "com.ru", "net.ru", "org.ru", "pp.ru", "spb.ru", "msk.ru",
            "asso.fr", "nom.fr", "tm.fr", "gouv.fr",
            "co.at", "or.at", "gv.at", "ac.at",
            "co.hu", "org.hu", "gov.hu", "edu.hu",
            "co.rs", "org.rs", "in.rs", "edu.rs", "gov.rs",
            "com.gr", "net.gr", "org.gr", "edu.gr", "gov.gr",
            "com.pt", "net.pt", "org.pt", "edu.pt", "gov.pt",
            "com.es", "nom.es", "org.es", "gob.es", "edu.es",
            "co.it", "edu.it", "gov.it",
            "co.de", "com.de",
            // Private/Platform public suffixes (PSL private section)
            "github.io", "gitlab.io", "bitbucket.io", "pages.dev", "workers.dev",
            "r2.dev", "vercel.app", "netlify.app", "netlify.com", "herokuapp.com",
            "appspot.com", "web.app", "firebaseapp.com", "cloudfront.net",
            "s3.amazonaws.com", "s3-us-west-2.amazonaws.com", "s3-eu-west-1.amazonaws.com",
            "execute-api.us-east-1.amazonaws.com", "azurewebsites.net", "blob.core.windows.net",
            "blogspot.com", "wordpress.com", "tumblr.com", "wixsite.com", "webflow.io",
            "glitch.me", "repl.co", "fly.dev", "render.com", "onrender.com", "surge.sh",
            "deno.dev", "ngrok.io", "trycloudflare.com", "duckdns.org", "ddns.net",
            "eu.org", "us.org", "uk.com", "eu.com", "us.com", "de.com", "co.com",
        ];
        let mut set = HashSet::with_capacity(SUFFIXES.len() * 2);
        for &s in SUFFIXES {
            set.insert(s);
        }
        Self {
            multi_label_suffixes: set,
        }
    }

    /// Computes the registrable domain (eTLD+1) for a hostname.
    pub fn registrable_domain(&self, host: &str) -> String {
        let norm = normalize_hostname(host);
        if norm.is_empty() || is_ip_literal(&norm) {
            return norm;
        }
        let labels: Vec<&str> = norm.split('.').filter(|l| !l.is_empty()).collect();
        if labels.len() <= 2 {
            return labels.join(".");
        }
        if labels.len() >= 4 {
            let last_three = format!(
                "{}.{}.{}",
                labels[labels.len() - 3],
                labels[labels.len() - 2],
                labels[labels.len() - 1]
            );
            if self.multi_label_suffixes.contains(last_three.as_str()) {
                return format!("{}.{}", labels[labels.len() - 4], last_three);
            }
        }
        let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
        if self.multi_label_suffixes.contains(last_two.as_str()) {
            return format!("{}.{}", labels[labels.len() - 3], last_two);
        }
        last_two
    }

    /// Returns `true` when `request_host` and `document_host` have different registrable domains.
    pub fn is_third_party(&self, request_host: &str, document_host: &str) -> bool {
        let req_norm = normalize_hostname(request_host);
        let doc_norm = normalize_hostname(document_host);
        if req_norm.is_empty() || doc_norm.is_empty() {
            return false;
        }
        self.registrable_domain(&req_norm) != self.registrable_domain(&doc_norm)
    }

    /// Iterates ancestor hostnames from `host` up to its TLD (e.g. `a.b.c.com` -> `b.c.com` -> `c.com` -> `com`).
    pub fn host_ancestors(host: &str) -> Vec<String> {
        let norm = normalize_hostname(host);
        if norm.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut cur = norm.as_str();
        loop {
            out.push(cur.to_string());
            match cur.find('.') {
                Some(dot) if dot + 1 < cur.len() => cur = &cur[dot + 1..],
                _ => break,
            }
        }
        out
    }
}

/// Reversed-label prefix trie mapping domain names to lists of values in O(labels) time.
#[derive(Debug, Clone)]
pub struct ShieldHostTrie<V> {
    nodes: Vec<HostTrieNode<V>>,
}

#[derive(Debug, Clone)]
struct HostTrieNode<V> {
    children: HashMap<String, usize>,
    values: Vec<V>,
}

impl<V> Default for ShieldHostTrie<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V> ShieldHostTrie<V> {
    /// Creates an empty host trie.
    pub fn new() -> Self {
        Self {
            nodes: vec![HostTrieNode {
                children: HashMap::new(),
                values: Vec::new(),
            }],
        }
    }

    /// Inserts `value` under `domain` (normalized lowercase, reversed by DNS labels).
    pub fn insert(&mut self, domain: &str, value: V) {
        let norm = normalize_hostname(domain);
        if norm.is_empty() {
            return;
        }
        let mut cur = 0usize;
        for label in norm.rsplit('.').filter(|s| !s.is_empty()) {
            let next_idx = if let Some(&idx) = self.nodes[cur].children.get(label) {
                idx
            } else {
                let idx = self.nodes.len();
                self.nodes.push(HostTrieNode {
                    children: HashMap::new(),
                    values: Vec::new(),
                });
                self.nodes[cur].children.insert(label.to_string(), idx);
                idx
            };
            cur = next_idx;
        }
        self.nodes[cur].values.push(value);
    }

    /// Collects all values registered on `host` or any of its parent domains (from TLD down to `host`).
    pub fn collect_ancestors(&self, host: &str) -> Vec<&V> {
        let norm = normalize_hostname(host);
        if norm.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut cur = 0usize;
        out.extend(self.nodes[0].values.iter());
        for label in norm.rsplit('.').filter(|s| !s.is_empty()) {
            if let Some(&next_idx) = self.nodes[cur].children.get(label) {
                cur = next_idx;
                out.extend(self.nodes[cur].values.iter());
            } else {
                break;
            }
        }
        out
    }

    /// Returns the total number of stored entries across all domains.
    pub fn len(&self) -> usize {
        self.nodes.iter().map(|n| n.values.len()).sum()
    }

    /// Returns `true` if no entries are stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Lightweight, non-allocating-friendly parsed URL representation preserving exact
/// query string slices, ordering, percent-encoding, and fragments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrlView {
    pub raw: String,
    pub scheme: String,
    pub authority: String,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

impl ParsedUrlView {
    /// Parses a URL string into scheme, host, port, path, raw query, and fragment.
    pub fn parse(url: &str) -> Self {
        let trimmed = url.trim();
        let (before_frag, fragment) = match trimmed.find('#') {
            Some(pos) => (&trimmed[..pos], Some(trimmed[pos + 1..].to_string())),
            None => (trimmed, None),
        };
        let (before_query, query) = match before_frag.find('?') {
            Some(pos) => (&before_frag[..pos], Some(before_frag[pos + 1..].to_string())),
            None => (before_frag, None),
        };

        let (scheme, after_scheme) = if let Some(idx) = before_query.find("://") {
            (
                before_query[..idx].to_ascii_lowercase(),
                &before_query[idx + 3..],
            )
        } else if let Some(rest) = before_query.strip_prefix("//") {
            (String::new(), rest)
        } else {
            (String::new(), before_query)
        };

        let (authority_raw, path) = match after_scheme.find('/') {
            Some(pos) => (&after_scheme[..pos], after_scheme[pos..].to_string()),
            None => (after_scheme, "/".to_string()),
        };

        let host_port = match authority_raw.rfind('@') {
            Some(at) => &authority_raw[at + 1..],
            None => authority_raw,
        };

        let (host, port) = if host_port.starts_with('[') {
            if let Some(close) = host_port.find(']') {
                let h = normalize_hostname(&host_port[..=close]);
                let p = host_port[close + 1..]
                    .strip_prefix(':')
                    .and_then(|ps| ps.parse::<u16>().ok());
                (h, p)
            } else {
                (normalize_hostname(host_port), None)
            }
        } else if let Some(colon) = host_port.rfind(':') {
            if let Ok(p) = host_port[colon + 1..].parse::<u16>() {
                (normalize_hostname(&host_port[..colon]), Some(p))
            } else {
                (normalize_hostname(host_port), None)
            }
        } else {
            (normalize_hostname(host_port), None)
        };

        Self {
            raw: trimmed.to_string(),
            scheme,
            authority: authority_raw.to_string(),
            host,
            port,
            path,
            query,
            fragment,
        }
    }

    /// Reconstructs the full URL string after replacing `query`.
    pub fn rebuild_with_query(&self, new_query: Option<&str>) -> String {
        let base_end = self
            .raw
            .find('?')
            .or_else(|| self.raw.find('#'))
            .unwrap_or(self.raw.len());
        let mut out = String::with_capacity(self.raw.len() + 16);
        out.push_str(&self.raw[..base_end]);
        if let Some(q) = new_query
            && !q.is_empty()
        {
            out.push('?');
            out.push_str(q);
        }
        if let Some(ref frag) = self.fragment {
            out.push('#');
            out.push_str(frag);
        }
        out
    }

    /// Returns an origin string (`scheme://host[:port]`) for fingerprinting and CORS contexts.
    pub fn origin_string(&self) -> String {
        if self.scheme.is_empty() {
            return self.host.clone();
        }
        match self.port {
            Some(p) => format!("{}://{}:{}", self.scheme, self.host, p),
            None => format!("{}://{}", self.scheme, self.host),
        }
    }
}

// ============================================================================
// 3. Pure-Rust Bounded Regex & ABP Pattern Compiler
// ============================================================================

/// Error returned when compiling a `/regex/` filter or procedural regex fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegexCompileError {
    pub message: String,
    pub position: usize,
}

impl fmt::Display for RegexCompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "regex error at byte {}: {}", self.position, self.message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RegexClassItem {
    Single(char),
    Range(char, char),
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RegexNode {
    Empty,
    Literal(char),
    AnyChar,
    AnchorStart,
    AnchorEnd,
    WordBoundary(bool),
    Class {
        negated: bool,
        items: Vec<RegexClassItem>,
    },
    Concat(Vec<RegexNode>),
    Alternate(Vec<RegexNode>),
    Repeat {
        inner: Box<RegexNode>,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    },
    Group(Box<RegexNode>),
}

/// Pure-Rust, step-bounded regex engine supporting character classes, quantifiers,
/// grouping, alternation, anchors, word boundaries, and `(?i)` case-insensitivity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShieldRegex {
    pattern: String,
    case_insensitive: bool,
    root: RegexNode,
    max_steps: usize,
}

impl ShieldRegex {
    /// Compiles a regex pattern string. Set `case_insensitive` for `/regex/i` semantics.
    pub fn compile(pattern: &str, case_insensitive: bool) -> Result<Self, RegexCompileError> {
        let mut effective_ci = case_insensitive;
        let mut src = pattern;
        if let Some(rest) = src.strip_prefix("(?i)") {
            effective_ci = true;
            src = rest;
        }
        let chars: Vec<char> = src.chars().collect();
        let mut parser = RegexParser {
            chars: &chars,
            pos: 0,
        };
        let root = parser.parse_alternation()?;
        if parser.pos < chars.len() {
            return Err(RegexCompileError {
                message: format!("unexpected trailing character '{}'", chars[parser.pos]),
                position: parser.pos,
            });
        }
        Ok(Self {
            pattern: pattern.to_string(),
            case_insensitive: effective_ci,
            root,
            max_steps: 50_000,
        })
    }

    /// Returns the original regex pattern text.
    pub fn as_str(&self) -> &str {
        &self.pattern
    }

    /// Returns whether matching is ASCII case-insensitive.
    pub fn is_case_insensitive(&self) -> bool {
        self.case_insensitive
    }

    /// Returns `true` if the regex matches anywhere inside `haystack`.
    pub fn is_match(&self, haystack: &str) -> bool {
        self.find(haystack).is_some()
    }

    /// Finds the first `(start_byte, end_byte)` match range in `haystack`.
    pub fn find(&self, haystack: &str) -> Option<(usize, usize)> {
        let chars: Vec<char> = haystack.chars().collect();
        let mut byte_offsets = Vec::with_capacity(chars.len() + 1);
        let mut acc = 0usize;
        for &c in &chars {
            byte_offsets.push(acc);
            acc += c.len_utf8();
        }
        byte_offsets.push(acc);

        let anchored_start = starts_with_start_anchor(&self.root);
        let max_start = if anchored_start { 0 } else { chars.len() };

        for start_idx in 0..=max_start {
            let mut steps = 0usize;
            if let Some(end_idx) = self.eval_node(
                &self.root,
                &chars,
                start_idx,
                &mut steps,
            ) {
                return Some((byte_offsets[start_idx], byte_offsets[end_idx]));
            }
        }
        None
    }

    fn eval_node(
        &self,
        node: &RegexNode,
        chars: &[char],
        pos: usize,
        steps: &mut usize,
    ) -> Option<usize> {
        *steps += 1;
        if *steps > self.max_steps {
            return None;
        }
        match node {
            RegexNode::Empty => Some(pos),
            RegexNode::Literal(expected) => {
                let actual = *chars.get(pos)?;
                if self.chars_equal(actual, *expected) {
                    Some(pos + 1)
                } else {
                    None
                }
            }
            RegexNode::AnyChar => {
                let actual = *chars.get(pos)?;
                if actual == '\n' {
                    None
                } else {
                    Some(pos + 1)
                }
            }
            RegexNode::AnchorStart => {
                if pos == 0 {
                    Some(pos)
                } else {
                    None
                }
            }
            RegexNode::AnchorEnd => {
                if pos == chars.len() {
                    Some(pos)
                } else {
                    None
                }
            }
            RegexNode::WordBoundary(positive) => {
                let left_word = pos > 0 && is_word_char(chars[pos - 1]);
                let right_word = pos < chars.len() && is_word_char(chars[pos]);
                let at_boundary = left_word != right_word;
                if at_boundary == *positive {
                    Some(pos)
                } else {
                    None
                }
            }
            RegexNode::Class { negated, items } => {
                let actual = *chars.get(pos)?;
                let mut matched = false;
                for item in items {
                    if self.class_item_matches(item, actual) {
                        matched = true;
                        break;
                    }
                }
                if matched != *negated {
                    Some(pos + 1)
                } else {
                    None
                }
            }
            RegexNode::Group(inner) => self.eval_node(inner, chars, pos, steps),
            RegexNode::Alternate(branches) => {
                for branch in branches {
                    if let Some(end) = self.eval_node(branch, chars, pos, steps) {
                        return Some(end);
                    }
                }
                None
            }
            RegexNode::Concat(seq) => self.eval_seq(seq, 0, chars, pos, steps),
            RegexNode::Repeat {
                inner,
                min,
                max,
                greedy,
            } => self.eval_repeat(inner, *min, *max, *greedy, &[], chars, pos, steps),
        }
    }

    fn eval_seq(
        &self,
        seq: &[RegexNode],
        idx: usize,
        chars: &[char],
        pos: usize,
        steps: &mut usize,
    ) -> Option<usize> {
        *steps += 1;
        if *steps > self.max_steps {
            return None;
        }
        if idx >= seq.len() {
            return Some(pos);
        }
        match &seq[idx] {
            RegexNode::Repeat {
                inner,
                min,
                max,
                greedy,
            } => self.eval_repeat(inner, *min, *max, *greedy, &seq[idx + 1..], chars, pos, steps),
            RegexNode::Alternate(branches) => {
                for branch in branches {
                    if let Some(mid) = self.eval_node(branch, chars, pos, steps)
                        && let Some(end) = self.eval_seq(seq, idx + 1, chars, mid, steps)
                    {
                        return Some(end);
                    }
                }
                None
            }
            RegexNode::Group(inner) => {
                // Allow backtracking inside a grouped alternation followed by remaining sequence.
                if let RegexNode::Alternate(branches) = inner.as_ref() {
                    for branch in branches {
                        if let Some(mid) = self.eval_node(branch, chars, pos, steps)
                            && let Some(end) = self.eval_seq(seq, idx + 1, chars, mid, steps)
                        {
                            return Some(end);
                        }
                    }
                    None
                } else {
                    let mid = self.eval_node(inner, chars, pos, steps)?;
                    self.eval_seq(seq, idx + 1, chars, mid, steps)
                }
            }
            other => {
                let mid = self.eval_node(other, chars, pos, steps)?;
                self.eval_seq(seq, idx + 1, chars, mid, steps)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_repeat(
        &self,
        inner: &RegexNode,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        rest: &[RegexNode],
        chars: &[char],
        pos: usize,
        steps: &mut usize,
    ) -> Option<usize> {
        let mut positions = Vec::new();
        let mut cur = pos;
        positions.push(cur);

        let limit = max.unwrap_or(chars.len() - pos + 1);
        for _ in 0..limit {
            if let Some(next) = self.eval_node(inner, chars, cur, steps) {
                if next == cur && positions.len() > min {
                    break;
                }
                cur = next;
                positions.push(cur);
                if cur > chars.len() {
                    break;
                }
            } else {
                break;
            }
        }

        if positions.len() - 1 < min {
            return None;
        }

        if greedy {
            for &candidate in positions[min..].iter().rev() {
                if let Some(end) = self.eval_seq(rest, 0, chars, candidate, steps) {
                    return Some(end);
                }
            }
        } else {
            for &candidate in &positions[min..] {
                if let Some(end) = self.eval_seq(rest, 0, chars, candidate, steps) {
                    return Some(end);
                }
            }
        }
        None
    }

    #[inline]
    fn chars_equal(&self, a: char, b: char) -> bool {
        if self.case_insensitive {
            a.eq_ignore_ascii_case(&b)
        } else {
            a == b
        }
    }

    fn class_item_matches(&self, item: &RegexClassItem, ch: char) -> bool {
        match item {
            RegexClassItem::Single(c) => self.chars_equal(ch, *c),
            RegexClassItem::Range(lo, hi) => {
                if self.case_insensitive {
                    let lc = ch.to_ascii_lowercase();
                    let l_lo = lo.to_ascii_lowercase();
                    let l_hi = hi.to_ascii_lowercase();
                    lc >= l_lo && lc <= l_hi
                } else {
                    ch >= *lo && ch <= *hi
                }
            }
            RegexClassItem::Digit => ch.is_ascii_digit(),
            RegexClassItem::NonDigit => !ch.is_ascii_digit(),
            RegexClassItem::Word => is_word_char(ch),
            RegexClassItem::NonWord => !is_word_char(ch),
            RegexClassItem::Space => ch.is_whitespace(),
            RegexClassItem::NonSpace => !ch.is_whitespace(),
        }
    }
}

#[inline]
fn is_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn starts_with_start_anchor(node: &RegexNode) -> bool {
    match node {
        RegexNode::AnchorStart => true,
        RegexNode::Concat(items) => items.first().is_some_and(starts_with_start_anchor),
        RegexNode::Group(inner) => starts_with_start_anchor(inner),
        _ => false,
    }
}

struct RegexParser<'a> {
    chars: &'a [char],
    pos: usize,
}

impl<'a> RegexParser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.chars.get(self.pos).copied()?;
        self.pos += 1;
        Some(ch)
    }

    fn parse_alternation(&mut self) -> Result<RegexNode, RegexCompileError> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap_or(RegexNode::Empty))
        } else {
            Ok(RegexNode::Alternate(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<RegexNode, RegexCompileError> {
        let mut items = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == ')' || ch == '|' {
                break;
            }
            let atom = self.parse_atom()?;
            let quantified = self.parse_quantifier(atom)?;
            items.push(quantified);
        }
        if items.is_empty() {
            Ok(RegexNode::Empty)
        } else if items.len() == 1 {
            Ok(items.pop().unwrap_or(RegexNode::Empty))
        } else {
            Ok(RegexNode::Concat(items))
        }
    }

    fn parse_atom(&mut self) -> Result<RegexNode, RegexCompileError> {
        let pos = self.pos;
        let ch = self.next().ok_or(RegexCompileError {
            message: "unexpected end of pattern".to_string(),
            position: pos,
        })?;
        match ch {
            '.' => Ok(RegexNode::AnyChar),
            '^' => Ok(RegexNode::AnchorStart),
            '$' => Ok(RegexNode::AnchorEnd),
            '[' => self.parse_char_class(),
            '(' => {
                // Skip non-capturing `(?:...)` or flag `(?:i:...)` header
                if self.peek() == Some('?') {
                    self.pos += 1;
                    if self.peek() == Some(':') {
                        self.pos += 1;
                    } else if self.peek() == Some('i') {
                        self.pos += 1;
                        if self.peek() == Some(':') {
                            self.pos += 1;
                        }
                    }
                }
                let inner = self.parse_alternation()?;
                if self.next() != Some(')') {
                    return Err(RegexCompileError {
                        message: "unclosed '(' group".to_string(),
                        position: self.pos,
                    });
                }
                Ok(RegexNode::Group(Box::new(inner)))
            }
            '\\' => self.parse_escape(),
            '*' | '+' | '?' => Err(RegexCompileError {
                message: format!("dangling quantifier '{ch}'"),
                position: pos,
            }),
            other => Ok(RegexNode::Literal(other)),
        }
    }

    fn parse_escape(&mut self) -> Result<RegexNode, RegexCompileError> {
        let pos = self.pos;
        let esc = self.next().ok_or(RegexCompileError {
            message: "trailing backslash".to_string(),
            position: pos,
        })?;
        match esc {
            'd' => Ok(RegexNode::Class {
                negated: false,
                items: vec![RegexClassItem::Digit],
            }),
            'D' => Ok(RegexNode::Class {
                negated: false,
                items: vec![RegexClassItem::NonDigit],
            }),
            'w' => Ok(RegexNode::Class {
                negated: false,
                items: vec![RegexClassItem::Word],
            }),
            'W' => Ok(RegexNode::Class {
                negated: false,
                items: vec![RegexClassItem::NonWord],
            }),
            's' => Ok(RegexNode::Class {
                negated: false,
                items: vec![RegexClassItem::Space],
            }),
            'S' => Ok(RegexNode::Class {
                negated: false,
                items: vec![RegexClassItem::NonSpace],
            }),
            'b' => Ok(RegexNode::WordBoundary(true)),
            'B' => Ok(RegexNode::WordBoundary(false)),
            'n' => Ok(RegexNode::Literal('\n')),
            'r' => Ok(RegexNode::Literal('\r')),
            't' => Ok(RegexNode::Literal('\t')),
            other => Ok(RegexNode::Literal(other)),
        }
    }

    fn parse_char_class(&mut self) -> Result<RegexNode, RegexCompileError> {
        let start_pos = self.pos;
        let mut negated = false;
        if self.peek() == Some('^') {
            negated = true;
            self.pos += 1;
        }
        let mut items = Vec::new();
        let mut first = true;
        while let Some(ch) = self.next() {
            if ch == ']' && !first {
                return Ok(RegexNode::Class { negated, items });
            }
            first = false;
            let resolved_item = if ch == '\\' {
                match self.next() {
                    Some('d') => {
                        items.push(RegexClassItem::Digit);
                        continue;
                    }
                    Some('D') => {
                        items.push(RegexClassItem::NonDigit);
                        continue;
                    }
                    Some('w') => {
                        items.push(RegexClassItem::Word);
                        continue;
                    }
                    Some('W') => {
                        items.push(RegexClassItem::NonWord);
                        continue;
                    }
                    Some('s') => {
                        items.push(RegexClassItem::Space);
                        continue;
                    }
                    Some('S') => {
                        items.push(RegexClassItem::NonSpace);
                        continue;
                    }
                    Some('n') => '\n',
                    Some('r') => '\r',
                    Some('t') => '\t',
                    Some(c) => c,
                    None => {
                        return Err(RegexCompileError {
                            message: "unterminated character class escape".to_string(),
                            position: self.pos,
                        });
                    }
                }
            } else {
                ch
            };

            if self.peek() == Some('-')
                && self.chars.get(self.pos + 1).copied().is_some_and(|n| n != ']')
            {
                self.pos += 1; // consume '-'
                let end_raw = self.next().ok_or(RegexCompileError {
                    message: "unterminated range in character class".to_string(),
                    position: self.pos,
                })?;
                let end_ch = if end_raw == '\\' {
                    self.next().unwrap_or('\\')
                } else {
                    end_raw
                };
                if resolved_item > end_ch {
                    return Err(RegexCompileError {
                        message: "character range out of order".to_string(),
                        position: self.pos,
                    });
                }
                items.push(RegexClassItem::Range(resolved_item, end_ch));
            } else {
                items.push(RegexClassItem::Single(resolved_item));
            }
        }
        Err(RegexCompileError {
            message: "unclosed '[' character class".to_string(),
            position: start_pos,
        })
    }

    fn parse_quantifier(&mut self, inner: RegexNode) -> Result<RegexNode, RegexCompileError> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.pos += 1;
                (0usize, None)
            }
            Some('+') => {
                self.pos += 1;
                (1usize, None)
            }
            Some('?') => {
                self.pos += 1;
                (0usize, Some(1usize))
            }
            Some('{') => {
                let save = self.pos;
                if let Some((lo, hi)) = self.try_parse_brace_quantifier() {
                    (lo, hi)
                } else {
                    self.pos = save;
                    return Ok(inner);
                }
            }
            _ => return Ok(inner),
        };
        let greedy = if self.peek() == Some('?') {
            self.pos += 1;
            false
        } else {
            true
        };
        Ok(RegexNode::Repeat {
            inner: Box::new(inner),
            min,
            max,
            greedy,
        })
    }

    fn try_parse_brace_quantifier(&mut self) -> Option<(usize, Option<usize>)> {
        if self.next()? != '{' {
            return None;
        }
        let mut lo = 0usize;
        let mut has_lo = false;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                has_lo = true;
                lo = lo.saturating_mul(10).saturating_add((c as u8 - b'0') as usize);
                self.pos += 1;
            } else {
                break;
            }
        }
        if !has_lo {
            return None;
        }
        match self.peek() {
            Some('}') => {
                self.pos += 1;
                Some((lo, Some(lo)))
            }
            Some(',') => {
                self.pos += 1;
                if self.peek() == Some('}') {
                    self.pos += 1;
                    return Some((lo, None));
                }
                let mut hi = 0usize;
                let mut has_hi = false;
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() {
                        has_hi = true;
                        hi = hi.saturating_mul(10).saturating_add((c as u8 - b'0') as usize);
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                if !has_hi || self.next() != Some('}') || hi < lo {
                    return None;
                }
                Some((lo, Some(hi)))
            }
            _ => None,
        }
    }
}

/// Checks ABP/uBlock separator byte semantics: anything except `[A-Za-z0-9_.\-%]`.
#[inline]
pub fn is_abp_separator_byte(b: u8) -> bool {
    !b.is_ascii_alphanumeric() && b != b'_' && b != b'-' && b != b'.' && b != b'%'
}

/// Iterative linear-space wildcard glob matcher supporting `*` and `^` (separator or EOL).
pub fn abp_glob_match(pattern: &[u8], text: &[u8], match_case: bool) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    loop {
        if pi < pattern.len() {
            match pattern[pi] {
                b'*' => {
                    pi += 1;
                    star = Some((pi, ti));
                    continue;
                }
                b'^' => {
                    if ti < text.len() && is_abp_separator_byte(text[ti]) {
                        pi += 1;
                        ti += 1;
                        continue;
                    }
                    if ti == text.len() {
                        pi += 1;
                        continue;
                    }
                }
                c => {
                    if ti < text.len() {
                        let same = if match_case {
                            text[ti] == c
                        } else {
                            text[ti].eq_ignore_ascii_case(&c)
                        };
                        if same {
                            pi += 1;
                            ti += 1;
                            continue;
                        }
                    }
                }
            }
        } else if ti == text.len() {
            return true;
        }
        match star {
            Some((sp, st)) if st < text.len() => {
                star = Some((sp, st + 1));
                pi = sp;
                ti = st + 1;
            }
            _ => return false,
        }
    }
}

/// Compiled network URL pattern supporting `||domain^`, `|prefix`, `suffix|`, `|exact|`,
/// wildcards `*`/`^`, literal substring, and `/regex/` filters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShieldPattern {
    /// Matches any URL.
    MatchAll,
    /// Anchored to domain label boundary (`||domain...`).
    DomainAnchored {
        anchor_domain: String,
        suffix_glob: String,
        right_anchor: bool,
        match_case: bool,
    },
    /// Anchored to URL start (`|http://...`) and optionally end (`|`).
    LeftAnchored {
        glob: String,
        right_anchor: bool,
        match_case: bool,
    },
    /// Anchored to URL end (`...tracking.js|`).
    RightAnchored { glob: String, match_case: bool },
    /// Unanchored literal substring (fast path without glob).
    LiteralSubstring { needle: String, match_case: bool },
    /// Unanchored glob containing `*` or `^`.
    WildcardGlob { glob: String, match_case: bool },
    /// Compiled regular expression (`/pattern/`).
    Regex(ShieldRegex),
}

impl ShieldPattern {
    /// Compiles an ABP/uBO pattern string (without options or `@@`).
    pub fn compile(raw: &str, match_case: bool) -> Result<Self, RegexCompileError> {
        if raw.is_empty() || raw == "*" {
            return Ok(Self::MatchAll);
        }
        if raw.starts_with('/') && raw.len() >= 2 && (raw.ends_with('/') || raw.ends_with("/i")) {
            let (body, ci) = if let Some(stripped) = raw.strip_suffix("/i") {
                (&stripped[1..], true)
            } else {
                (&raw[1..raw.len() - 1], !match_case)
            };
            let regex = ShieldRegex::compile(body, ci)?;
            return Ok(Self::Regex(regex));
        }

        let mut work = raw;
        let is_domain_anchor = if let Some(rest) = work.strip_prefix("||") {
            work = rest;
            true
        } else {
            false
        };
        let is_left_anchor = if !is_domain_anchor {
            if let Some(rest) = work.strip_prefix('|') {
                work = rest;
                true
            } else {
                false
            }
        } else {
            false
        };
        let is_right_anchor = if let Some(rest) = work.strip_suffix('|') {
            work = rest;
            true
        } else {
            false
        };

        let normalized = if match_case {
            work.to_string()
        } else {
            work.to_ascii_lowercase()
        };

        if is_domain_anchor {
            let domain_end = normalized
                .find(['/', '^', '*', '?'])
                .unwrap_or(normalized.len());
            let anchor_domain = normalized[..domain_end].to_string();
            return Ok(Self::DomainAnchored {
                anchor_domain,
                suffix_glob: normalized,
                right_anchor: is_right_anchor,
                match_case,
            });
        }

        if is_left_anchor {
            return Ok(Self::LeftAnchored {
                glob: normalized,
                right_anchor: is_right_anchor,
                match_case,
            });
        }

        if is_right_anchor {
            return Ok(Self::RightAnchored {
                glob: normalized,
                match_case,
            });
        }

        if !normalized.contains('*') && !normalized.contains('^') {
            return Ok(Self::LiteralSubstring {
                needle: normalized,
                match_case,
            });
        }

        Ok(Self::WildcardGlob {
            glob: normalized,
            match_case,
        })
    }

    /// Evaluates the compiled pattern against a parsed URL view.
    pub fn matches_url(&self, url: &ParsedUrlView) -> bool {
        match self {
            Self::MatchAll => true,
            Self::Regex(re) => re.is_match(&url.raw),
            Self::LiteralSubstring { needle, match_case } => {
                if *match_case {
                    url.raw.contains(needle.as_str())
                } else {
                    contains_ascii_ci(&url.raw, needle)
                }
            }
            Self::WildcardGlob { glob, match_case } => {
                let mut pat = Vec::with_capacity(glob.len() + 2);
                pat.push(b'*');
                pat.extend_from_slice(glob.as_bytes());
                pat.push(b'*');
                abp_glob_match(&pat, url.raw.as_bytes(), *match_case)
            }
            Self::LeftAnchored {
                glob,
                right_anchor,
                match_case,
            } => {
                let mut pat = Vec::with_capacity(glob.len() + 1);
                pat.extend_from_slice(glob.as_bytes());
                if !*right_anchor {
                    pat.push(b'*');
                }
                abp_glob_match(&pat, url.raw.as_bytes(), *match_case)
            }
            Self::RightAnchored { glob, match_case } => {
                let mut pat = Vec::with_capacity(glob.len() + 1);
                pat.push(b'*');
                pat.extend_from_slice(glob.as_bytes());
                abp_glob_match(&pat, url.raw.as_bytes(), *match_case)
            }
            Self::DomainAnchored {
                anchor_domain,
                suffix_glob,
                right_anchor,
                match_case,
            } => {
                if !anchor_domain.is_empty() && !host_is_sub_or_equal(&url.host, anchor_domain) {
                    return false;
                }
                let after_scheme = if let Some(idx) = url.raw.find("://") {
                    &url.raw[idx + 3..]
                } else if let Some(rest) = url.raw.strip_prefix("//") {
                    rest
                } else {
                    &url.raw
                };
                let mut pat = Vec::with_capacity(suffix_glob.len() + 1);
                pat.extend_from_slice(suffix_glob.as_bytes());
                if !*right_anchor {
                    pat.push(b'*');
                }
                if abp_glob_match(&pat, after_scheme.as_bytes(), *match_case) {
                    return true;
                }
                // Walk subdomain prefixes (`sub.ads.example.com/...` -> `ads.example.com/...`)
                let bytes = after_scheme.as_bytes();
                let auth_end = bytes
                    .iter()
                    .position(|&b| b == b'/' || b == b'?' || b == b'#')
                    .unwrap_or(bytes.len());
                for (idx, &b) in bytes[..auth_end].iter().enumerate() {
                    if b == b'.'
                        && idx + 1 < auth_end
                        && abp_glob_match(&pat, &bytes[idx + 1..], *match_case)
                    {
                        return true;
                    }
                }
                false
            }
        }
    }

    /// Returns the anchor domain if this pattern is a `||domain...` rule.
    pub fn anchor_domain(&self) -> Option<&str> {
        match self {
            Self::DomainAnchored { anchor_domain, .. } if !anchor_domain.is_empty() => {
                Some(anchor_domain.as_str())
            }
            _ => None,
        }
    }
}

#[inline]
fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.len() > h.len() {
        return false;
    }
    'outer: for start in 0..=(h.len() - n.len()) {
        for i in 0..n.len() {
            if h[start + i].to_ascii_lowercase() != n[i] {
                continue 'outer;
            }
        }
        return true;
    }
    false
}

// ============================================================================
// 4. 256-Bit Bloom Filter, Blocked Bloom Table & Multi-Token Index
// ============================================================================

/// Fixed-size 256-bit (32-byte) stack-allocated Bloom filter with Kirsch-Mitzenmacher
/// double hashing across four 64-bit words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BloomFilter256 {
    words: [u64; 4],
    num_probes: u8,
}

impl Default for BloomFilter256 {
    fn default() -> Self {
        Self::new(5)
    }
}

impl BloomFilter256 {
    /// Creates an empty 256-bit Bloom filter using `num_probes` bit probes (clamped to `1..=16`).
    #[inline]
    pub const fn new(num_probes: u8) -> Self {
        let k = if num_probes == 0 {
            1
        } else if num_probes > 16 {
            16
        } else {
            num_probes
        };
        Self {
            words: [0u64; 4],
            num_probes: k,
        }
    }

    /// Reconstructs a 256-bit Bloom filter from raw 64-bit words.
    #[inline]
    pub const fn from_words(words: [u64; 4], num_probes: u8) -> Self {
        Self {
            words,
            num_probes: if num_probes == 0 { 5 } else { num_probes },
        }
    }

    /// Returns the underlying `[u64; 4]` words.
    #[inline]
    pub const fn as_words(&self) -> &[u64; 4] {
        &self.words
    }

    /// Clears all bits to zero.
    #[inline]
    pub fn clear(&mut self) {
        self.words = [0u64; 4];
    }

    /// Inserts a 64-bit hash digest into the 256-bit block using double hashing.
    #[inline]
    pub fn insert_hash(&mut self, hash: u64) {
        let h1 = mix_bloom_hash(hash);
        let h2 = mix_bloom_hash(hash ^ 0x9e37_79b9_7f4a_7c15);
        for i in 0..u64::from(self.num_probes) {
            let probe = h1.wrapping_add(i.wrapping_mul(h2));
            let bit_idx = ((probe >> 56) as usize) & 255;
            self.words[bit_idx >> 6] |= 1u64 << (bit_idx & 63);
        }
    }

    /// Inserts a byte slice (normalized to ASCII lowercase FNV-1a).
    #[inline]
    pub fn insert_token(&mut self, token: &[u8]) {
        self.insert_hash(fnv1a_64_lower(token));
    }

    /// Returns `false` if the hash is definitely absent; `true` if it may be present.
    #[inline]
    pub fn may_contain_hash(&self, hash: u64) -> bool {
        let h1 = mix_bloom_hash(hash);
        let h2 = mix_bloom_hash(hash ^ 0x9e37_79b9_7f4a_7c15);
        for i in 0..u64::from(self.num_probes) {
            let probe = h1.wrapping_add(i.wrapping_mul(h2));
            let bit_idx = ((probe >> 56) as usize) & 255;
            if (self.words[bit_idx >> 6] & (1u64 << (bit_idx & 63))) == 0 {
                return false;
            }
        }
        true
    }

    /// Returns `false` if the token is definitely absent; `true` if it may be present.
    #[inline]
    pub fn may_contain_token(&self, token: &[u8]) -> bool {
        self.may_contain_hash(fnv1a_64_lower(token))
    }

    /// Computes bitwise OR union with another 256-bit Bloom filter.
    #[inline]
    pub fn union_with(&mut self, other: &Self) {
        for i in 0..4 {
            self.words[i] |= other.words[i];
        }
    }

    /// Counts the total number of set bits (0..=256).
    #[inline]
    pub fn popcount(&self) -> u32 {
        self.words.iter().map(|w| w.count_ones()).sum()
    }

    /// Returns the fraction of set bits in `0.0..=1.0`.
    #[inline]
    pub fn fill_ratio(&self) -> f64 {
        f64::from(self.popcount()) / 256.0
    }

    /// Estimates instantaneous false-positive probability `(fill_ratio)^k`.
    #[inline]
    pub fn estimated_fp_rate(&self) -> f64 {
        self.fill_ratio().powi(i32::from(self.num_probes))
    }
}

/// Cache-line-aligned blocked Bloom filter composed of `BloomFilter256` blocks,
/// engineered for 100K+ filter rules with O(1) fast-reject queries.
#[derive(Debug, Clone)]
pub struct BlockedBloomFilter256 {
    blocks: Vec<BloomFilter256>,
    inserted_count: usize,
}

impl Default for BlockedBloomFilter256 {
    fn default() -> Self {
        Self::with_capacity(16_384, 5)
    }
}

#[inline]
const fn mix_bloom_hash(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

impl BlockedBloomFilter256 {
    /// Allocates a blocked 256-bit Bloom filter sized for `expected_items` (~16 bits/item).
    pub fn with_capacity(expected_items: usize, num_probes: u8) -> Self {
        let min_bits = expected_items.max(256).saturating_mul(16);
        let block_count = min_bits.div_ceil(256).next_power_of_two().max(8);
        Self {
            blocks: vec![BloomFilter256::new(num_probes); block_count],
            inserted_count: 0,
        }
    }

    /// Inserts a 64-bit token/domain hash into its designated 256-bit block.
    #[inline]
    pub fn insert_hash(&mut self, hash: u64) {
        let mixed = mix_bloom_hash(hash);
        let mask = self.blocks.len() - 1;
        let block_idx = ((mixed >> 32) as usize) & mask;
        self.blocks[block_idx].insert_hash(mixed);
        self.inserted_count += 1;
    }

    /// Checks whether `hash` might exist in the indexed rule corpus.
    #[inline]
    pub fn may_contain_hash(&self, hash: u64) -> bool {
        let mixed = mix_bloom_hash(hash);
        let mask = self.blocks.len() - 1;
        let block_idx = ((mixed >> 32) as usize) & mask;
        self.blocks[block_idx].may_contain_hash(mixed)
    }

    /// Clears all blocks and resets item count.
    pub fn clear(&mut self) {
        for block in &mut self.blocks {
            block.clear();
        }
        self.inserted_count = 0;
    }

    /// Returns number of 256-bit blocks.
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// Returns total allocated bit capacity.
    pub fn total_bits(&self) -> usize {
        self.blocks.len() * 256
    }

    /// Returns approximate memory footprint in bytes.
    pub fn memory_bytes(&self) -> usize {
        self.blocks.len() * std::mem::size_of::<BloomFilter256>()
    }

    /// Returns total set bits across all 256-bit blocks.
    pub fn total_popcount(&self) -> u64 {
        self.blocks.iter().map(|b| u64::from(b.popcount())).sum()
    }

    /// Estimates overall false-positive probability across blocks.
    pub fn estimated_fp_rate(&self) -> f64 {
        if self.blocks.is_empty() {
            return 1.0;
        }
        let sum: f64 = self.blocks.iter().map(|b| b.estimated_fp_rate()).sum();
        sum / (self.blocks.len() as f64)
    }

    /// Returns total insertions performed.
    pub fn inserted_count(&self) -> usize {
        self.inserted_count
    }
}

/// Extracts normalized lowercase alphanumeric tokens (length >= 2) from a URL or pattern.
pub fn extract_url_tokens(input: &str) -> Vec<u64> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(16);
    let mut start: Option<usize> = None;
    for (idx, &b) in bytes.iter().enumerate() {
        if b.is_ascii_alphanumeric() {
            if start.is_none() {
                start = Some(idx);
            }
        } else if let Some(s) = start.take()
            && idx - s >= 2
        {
            out.push(fnv1a_64_lower(&bytes[s..idx]));
        }
    }
    if let Some(s) = start
        && bytes.len() - s >= 2
    {
        out.push(fnv1a_64_lower(&bytes[s..]));
    }
    out
}

/// Extracts token candidates from an ABP pattern, ignoring wildcard-adjacent fragments
/// that might be split across `*` boundaries.
pub fn extract_pinned_pattern_tokens(pattern_raw: &str) -> Vec<u64> {
    let cleaned = pattern_raw
        .trim_start_matches("||")
        .trim_start_matches('|')
        .trim_end_matches('|');
    if cleaned.starts_with('/') && (cleaned.ends_with('/') || cleaned.ends_with("/i")) {
        return Vec::new();
    }
    let bytes = cleaned.as_bytes();
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut bounded_left = true;
    for (idx, &b) in bytes.iter().enumerate() {
        if b.is_ascii_alphanumeric() {
            if start.is_none() {
                start = Some(idx);
                bounded_left = idx == 0 || bytes[idx - 1] != b'*';
            }
        } else if let Some(s) = start.take() {
            let bounded_right = b != b'*';
            if bounded_left && bounded_right && idx - s >= 2 {
                let slice = &bytes[s..idx];
                if !is_stopword_token(slice) {
                    out.push(fnv1a_64_lower(slice));
                }
            }
        }
    }
    if let Some(s) = start
        && bounded_left
        && bytes.len() - s >= 2
    {
        let slice = &bytes[s..];
        if !is_stopword_token(slice) {
            out.push(fnv1a_64_lower(slice));
        }
    }
    out
}

#[inline]
fn is_stopword_token(token: &[u8]) -> bool {
    let lower: Vec<u8> = token.iter().map(|b| b.to_ascii_lowercase()).collect();
    matches!(
        lower.as_slice(),
        b"http" | b"https" | b"www" | b"com" | b"net" | b"org" | b"html" | b"htm"
    )
}

/// High-throughput multi-token & domain-anchor index accelerated by `BlockedBloomFilter256`.
#[derive(Debug, Clone)]
pub struct FilterTokenIndex {
    bloom: BlockedBloomFilter256,
    domain_buckets: HashMap<u64, Vec<usize>>,
    token_buckets: HashMap<u64, Vec<usize>>,
    generic_rules: Vec<usize>,
    indexed_rule_count: usize,
}

impl Default for FilterTokenIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl FilterTokenIndex {
    /// Creates an empty token index.
    pub fn new() -> Self {
        Self {
            bloom: BlockedBloomFilter256::with_capacity(1024, 5),
            domain_buckets: HashMap::new(),
            token_buckets: HashMap::new(),
            generic_rules: Vec::new(),
            indexed_rule_count: 0,
        }
    }

    /// Builds an optimized token & domain-anchor index over `(rule_index, pattern_raw, anchor_domain)`.
    /// Uses global token corpus frequencies to select the rarest token per rule, minimizing
    /// bucket fan-out across 100K+ rules.
    pub fn build<'a, I>(entries: I) -> Self
    where
        I: IntoIterator<Item = (usize, &'a str, Option<&'a str>)>,
    {
        let collected: Vec<(usize, &'a str, Option<&'a str>)> = entries.into_iter().collect();
        let expected = collected.len().max(256);
        let mut bloom = BlockedBloomFilter256::with_capacity(expected * 2, 5);
        let mut token_freq: HashMap<u64, usize> = HashMap::with_capacity(expected);
        let mut rule_tokens: Vec<(usize, Option<&'a str>, Vec<u64>)> =
            Vec::with_capacity(collected.len());

        for (rule_idx, raw_pat, anchor) in collected {
            if let Some(dom) = anchor {
                let dom_hash = fnv1a_64_lower(dom.as_bytes());
                bloom.insert_hash(dom_hash);
                rule_tokens.push((rule_idx, Some(dom), Vec::new()));
                continue;
            }
            let toks = extract_pinned_pattern_tokens(raw_pat);
            for &t in &toks {
                *token_freq.entry(t).or_insert(0) += 1;
            }
            rule_tokens.push((rule_idx, None, toks));
        }

        let mut domain_buckets: HashMap<u64, Vec<usize>> = HashMap::new();
        let mut token_buckets: HashMap<u64, Vec<usize>> = HashMap::new();
        let mut generic_rules = Vec::new();
        let indexed_rule_count = rule_tokens.len();

        for (rule_idx, anchor_opt, toks) in rule_tokens {
            if let Some(dom) = anchor_opt {
                let dom_hash = fnv1a_64_lower(dom.as_bytes());
                domain_buckets.entry(dom_hash).or_default().push(rule_idx);
            } else if let Some((&rarest_tok, _)) = toks
                .iter()
                .map(|t| (t, token_freq.get(t).copied().unwrap_or(usize::MAX)))
                .min_by_key(|&(_, freq)| freq)
            {
                bloom.insert_hash(rarest_tok);
                token_buckets.entry(rarest_tok).or_default().push(rule_idx);
            } else {
                generic_rules.push(rule_idx);
            }
        }

        Self {
            bloom,
            domain_buckets,
            token_buckets,
            generic_rules,
            indexed_rule_count,
        }
    }

    /// Queries candidate rule indices for a request's URL tokens and host ancestor hashes.
    /// Uses `BlockedBloomFilter256` to reject non-matching buckets before touching hash maps.
    pub fn collect_candidates(
        &self,
        url_token_hashes: &[u64],
        host_ancestor_hashes: &[u64],
        out: &mut Vec<usize>,
    ) {
        out.clear();
        for &dh in host_ancestor_hashes {
            if self.bloom.may_contain_hash(dh)
                && let Some(bucket) = self.domain_buckets.get(&dh)
            {
                out.extend_from_slice(bucket);
            }
        }
        for &th in url_token_hashes {
            if self.bloom.may_contain_hash(th)
                && let Some(bucket) = self.token_buckets.get(&th)
            {
                out.extend_from_slice(bucket);
            }
        }
        out.extend_from_slice(&self.generic_rules);
        if out.len() > 1 {
            out.sort_unstable();
            out.dedup();
        }
    }

    /// Returns a reference to the underlying `BlockedBloomFilter256`.
    pub fn bloom_filter(&self) -> &BlockedBloomFilter256 {
        &self.bloom
    }

    /// Returns number of indexed rules in this partition.
    pub fn indexed_rule_count(&self) -> usize {
        self.indexed_rule_count
    }

    /// Returns number of tokenless generic fallback rules.
    pub fn generic_rule_count(&self) -> usize {
        self.generic_rules.len()
    }
}

// ============================================================================
// 5. Network Rules, Options, Precedence Engine & $badfilter Compiler
// ============================================================================

/// Bitmask of network resource types matching uBlock Origin / Chromium `RequestDestination`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResourceTypeMask(pub u32);

impl ResourceTypeMask {
    pub const SCRIPT: u32 = 1 << 0;
    pub const IMAGE: u32 = 1 << 1;
    pub const STYLESHEET: u32 = 1 << 2;
    pub const SUBDOCUMENT: u32 = 1 << 3;
    pub const XMLHTTPREQUEST: u32 = 1 << 4;
    pub const MEDIA: u32 = 1 << 5;
    pub const FONT: u32 = 1 << 6;
    pub const WEBSOCKET: u32 = 1 << 7;
    pub const PING: u32 = 1 << 8;
    pub const DOCUMENT: u32 = 1 << 9;
    pub const OBJECT: u32 = 1 << 10;
    pub const POPUP: u32 = 1 << 11;
    pub const CSP_REPORT: u32 = 1 << 12;
    pub const OTHER: u32 = 1 << 13;
    pub const ALL: u32 = 0xFFFF_FFFF;

    /// Parses a uBO/ABP resource option token (without leading `~`).
    pub fn from_option_token(opt: &str) -> Option<u32> {
        match opt {
            "script" => Some(Self::SCRIPT),
            "image" => Some(Self::IMAGE),
            "stylesheet" | "css" => Some(Self::STYLESHEET),
            "subdocument" | "frame" => Some(Self::SUBDOCUMENT),
            "xmlhttprequest" | "xhr" | "fetch" => Some(Self::XMLHTTPREQUEST),
            "media" => Some(Self::MEDIA),
            "font" => Some(Self::FONT),
            "websocket" => Some(Self::WEBSOCKET),
            "ping" | "beacon" => Some(Self::PING),
            "document" | "doc" => Some(Self::DOCUMENT),
            "object" | "object-subrequest" => Some(Self::OBJECT),
            "popup" => Some(Self::POPUP),
            "csp_report" | "csp-report" => Some(Self::CSP_REPORT),
            "other" => Some(Self::OTHER),
            "all" => Some(Self::ALL),
            _ => None,
        }
    }

    /// Evaluates whether this request resource type matches `include` and `exclude` masks.
    #[inline]
    pub fn matches(self, include: u32, exclude: u32) -> bool {
        if (self.0 & exclude) != 0 {
            return false;
        }
        if include == 0 || include == Self::ALL {
            true
        } else {
            (self.0 & include) != 0
        }
    }
}

/// Domain inclusion/exclusion set supporting `$domain=a.com|~b.com|site.*`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DomainSet {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

impl DomainSet {
    /// Parses a separator-delimited domain constraint list (`|` for `$domain=`, `,` for cosmetic).
    pub fn parse(spec: &str, sep: char) -> Self {
        let mut include = Vec::new();
        let mut exclude = Vec::new();
        for item in spec.split(sep) {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(neg) = trimmed.strip_prefix('~') {
                let norm = normalize_hostname(neg);
                if !norm.is_empty() {
                    exclude.push(norm);
                }
            } else {
                let norm = normalize_hostname(trimmed);
                if !norm.is_empty() {
                    include.push(norm);
                }
            }
        }
        include.sort_unstable();
        include.dedup();
        exclude.sort_unstable();
        exclude.dedup();
        Self { include, exclude }
    }

    /// Returns `true` if no domain constraints exist.
    pub fn is_empty(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty()
    }

    /// Evaluates whether `host` satisfies include/exclude constraints (including `prefix.*` entity matching).
    pub fn matches_host(&self, host: &str, ps: &PublicSuffixMatcher) -> bool {
        let norm = normalize_hostname(host);
        if norm.is_empty() {
            return self.include.is_empty();
        }
        for ex in &self.exclude {
            if domain_pattern_matches(&norm, ex, ps) {
                return false;
            }
        }
        if self.include.is_empty() {
            return true;
        }
        self.include
            .iter()
            .any(|inc| domain_pattern_matches(&norm, inc, ps))
    }

    /// Evaluates `$denyallow=` semantics: blocks only if host does NOT match listed domains.
    pub fn matches_denyallow(&self, target_host: &str, ps: &PublicSuffixMatcher) -> bool {
        if self.include.is_empty() {
            return true;
        }
        let norm = normalize_hostname(target_host);
        !self
            .include
            .iter()
            .any(|allowed| domain_pattern_matches(&norm, allowed, ps))
    }

    /// Canonical string representation for `$badfilter` signature matching.
    pub fn canonical(&self) -> String {
        let mut parts = Vec::with_capacity(self.include.len() + self.exclude.len());
        for d in &self.include {
            parts.push(d.clone());
        }
        for d in &self.exclude {
            parts.push(format!("~{d}"));
        }
        parts.sort_unstable();
        parts.join("|")
    }
}

fn domain_pattern_matches(host: &str, pattern: &str, ps: &PublicSuffixMatcher) -> bool {
    if let Some(entity) = pattern.strip_suffix(".*") {
        let reg = ps.registrable_domain(host);
        if let Some((prefix, _)) = reg.split_once('.')
            && (prefix == entity || host.starts_with(&format!("{entity}.")))
        {
            return true;
        }
        return host.split('.').any(|lbl| lbl == entity);
    }
    host_is_sub_or_equal(host, pattern)
}

/// Specification for `$removeparam=...` rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveParamSpec {
    /// Bare `$removeparam`: strips all query parameters on matching requests.
    AllParams,
    /// Exact parameter name (`$removeparam=fbclid`).
    ExactName(String),
    /// Exact parameter `name=value` pair (`$removeparam=ref=share`).
    ExactNameValue { name: String, value: String },
    /// Negated parameter (`$removeparam=~keep_me`): strips everything EXCEPT matching name.
    KeepOnlyName(String),
    /// Regex matching `name` or `name=value` (`$removeparam=/^utm_/`).
    Regex(ShieldRegex),
}

impl RemoveParamSpec {
    /// Parses a `$removeparam` option argument.
    pub fn parse(arg: Option<&str>) -> Result<Self, RegexCompileError> {
        let Some(raw) = arg else {
            return Ok(Self::AllParams);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(Self::AllParams);
        }
        if trimmed.starts_with('/') && (trimmed.ends_with('/') || trimmed.ends_with("/i")) {
            let (body, ci) = if let Some(s) = trimmed.strip_suffix("/i") {
                (&s[1..], true)
            } else {
                (&trimmed[1..trimmed.len() - 1], false)
            };
            return Ok(Self::Regex(ShieldRegex::compile(body, ci)?));
        }
        if let Some(keep) = trimmed.strip_prefix('~') {
            return Ok(Self::KeepOnlyName(keep.to_string()));
        }
        if let Some((name, val)) = trimmed.split_once('=') {
            return Ok(Self::ExactNameValue {
                name: name.to_string(),
                value: val.to_string(),
            });
        }
        Ok(Self::ExactName(trimmed.to_string()))
    }

    /// Returns `true` if a raw `key` / `raw_pair` (`key=val` or `key`) should be stripped.
    pub fn should_strip(&self, decoded_or_raw_key: &str, raw_pair: &str) -> bool {
        match self {
            Self::AllParams => true,
            Self::ExactName(name) => decoded_or_raw_key == name,
            Self::ExactNameValue { name, value } => {
                if decoded_or_raw_key != name {
                    return false;
                }
                raw_pair
                    .split_once('=')
                    .is_some_and(|(_, v)| v == value)
            }
            Self::KeepOnlyName(keep) => decoded_or_raw_key != keep,
            Self::Regex(re) => re.is_match(raw_pair),
        }
    }

    /// Canonical key for `$badfilter` matching.
    pub fn canonical(&self) -> String {
        match self {
            Self::AllParams => String::new(),
            Self::ExactName(s) => s.clone(),
            Self::ExactNameValue { name, value } => format!("{name}={value}"),
            Self::KeepOnlyName(s) => format!("~{s}"),
            Self::Regex(re) => format!("/{}/", re.as_str()),
        }
    }
}

/// Directive for `$redirect=name[:priority]` and `$redirect-rule=name[:priority]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedirectDirective {
    pub target: String,
    pub priority: i32,
    pub rule_only: bool,
}

impl RedirectDirective {
    /// Parses `name` or `name:priority`.
    pub fn parse(raw: &str, rule_only: bool) -> Self {
        let trimmed = raw.trim();
        if let Some((name, prio_str)) = trimmed.rsplit_once(':')
            && let Ok(prio) = prio_str.parse::<i32>()
        {
            return Self {
                target: name.to_string(),
                priority: prio,
                rule_only,
            };
        }
        Self {
            target: trimmed.to_string(),
            priority: 0,
            rule_only,
        }
    }
}

/// Header-matching directive for `$header=name[:value_or_regex]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderCheck {
    pub name: String,
    pub value_regex: Option<ShieldRegex>,
    pub value_substring: Option<String>,
}

impl HeaderCheck {
    /// Parses a `$header=name` or `$header=name:pattern` option.
    pub fn parse(raw: &str) -> Result<Self, RegexCompileError> {
        let trimmed = raw.trim();
        if let Some((name, val)) = trimmed.split_once(':') {
            let val_trim = val.trim();
            if val_trim.starts_with('/') && (val_trim.ends_with('/') || val_trim.ends_with("/i")) {
                let (body, ci) = if let Some(s) = val_trim.strip_suffix("/i") {
                    (&s[1..], true)
                } else {
                    (&val_trim[1..val_trim.len() - 1], false)
                };
                return Ok(Self {
                    name: name.trim().to_ascii_lowercase(),
                    value_regex: Some(ShieldRegex::compile(body, ci)?),
                    value_substring: None,
                });
            }
            Ok(Self {
                name: name.trim().to_ascii_lowercase(),
                value_regex: None,
                value_substring: Some(val_trim.to_ascii_lowercase()),
            })
        } else {
            Ok(Self {
                name: trimmed.to_ascii_lowercase(),
                value_regex: None,
                value_substring: None,
            })
        }
    }

    /// Evaluates response header pairs against this `$header=` constraint.
    pub fn matches_headers(&self, headers: &[(String, String)]) -> bool {
        for (k, v) in headers {
            if k.trim().to_ascii_lowercase() != self.name {
                continue;
            }
            if let Some(ref re) = self.value_regex {
                if re.is_match(v) {
                    return true;
                }
            } else if let Some(ref sub) = self.value_substring {
                if v.to_ascii_lowercase().contains(sub.as_str()) {
                    return true;
                }
            } else {
                return true;
            }
        }
        false
    }
}

/// Document-level exception flags supported on `@@` rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DocumentExceptionFlags {
    pub document: bool,
    pub elemhide: bool,
    pub generichide: bool,
    pub specifichide: bool,
}

/// Effective action of a compiled `NetworkRule`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleAction {
    Allow,
    AllowImportant,
    Block,
    BlockImportant,
    Redirect {
        surrogate: String,
        priority: i32,
        rule_only: bool,
    },
    RemoveParam(RemoveParamSpec),
    Csp(String),
    HeaderBlock(HeaderCheck),
    BadFilter,
}

/// Compiled network filter rule modeled on uBlock Origin / Brave adblock-rust.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkRule {
    pub id: usize,
    pub raw: String,
    pub pattern_raw: String,
    pub pattern: ShieldPattern,
    pub is_exception: bool,
    pub is_important: bool,
    pub is_badfilter: bool,
    pub match_case: bool,
    pub third_party: Option<bool>,
    pub include_types: u32,
    pub exclude_types: u32,
    pub domains: DomainSet,
    pub to_domains: DomainSet,
    pub denyallow: DomainSet,
    pub redirect: Option<RedirectDirective>,
    pub removeparam: Option<RemoveParamSpec>,
    pub csp: Option<String>,
    pub header: Option<HeaderCheck>,
    pub doc_exceptions: DocumentExceptionFlags,
    pub action: RuleAction,
    pub canonical_key: String,
}

impl NetworkRule {
    /// Parses a single ABP/uBO/AdGuard network rule line. Returns `Ok(None)` for comments,
    /// empty lines, or cosmetic rules (`##`, `#@#`, etc.).
    pub fn parse(line: &str, rule_id: usize) -> Result<Option<Self>, RegexCompileError> {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('!')
            || trimmed.starts_with('[')
            || contains_cosmetic_marker(trimmed)
        {
            return Ok(None);
        }

        let (is_exception, body) = if let Some(rest) = trimmed.strip_prefix("@@") {
            (true, rest)
        } else {
            (false, trimmed)
        };

        let (pat_part, opts_part) = split_pattern_and_options(body);

        let mut is_important = false;
        let mut is_badfilter = false;
        let mut match_case = false;
        let mut third_party: Option<bool> = None;
        let mut include_types: u32 = 0;
        let mut exclude_types: u32 = 0;
        let mut domains = DomainSet::default();
        let mut to_domains = DomainSet::default();
        let mut denyallow = DomainSet::default();
        let mut redirect: Option<RedirectDirective> = None;
        let mut removeparam: Option<RemoveParamSpec> = None;
        let mut csp: Option<String> = None;
        let mut header: Option<HeaderCheck> = None;
        let mut doc_exceptions = DocumentExceptionFlags::default();

        let mut last_domain_target: Option<u8> = None; // 1=domains, 2=to_domains, 3=denyallow

        if let Some(opts) = opts_part {
            for opt_raw in split_options_csv(opts) {
                let opt = opt_raw.trim();
                if opt.is_empty() {
                    continue;
                }
                if let Some((key, val)) = opt.split_once('=') {
                    last_domain_target = None;
                    let k_lower = key.trim().to_ascii_lowercase();
                    match k_lower.as_str() {
                        "domain" | "from" => {
                            domains = DomainSet::parse(val, '|');
                            last_domain_target = Some(1);
                        }
                        "to" => {
                            to_domains = DomainSet::parse(val, '|');
                            last_domain_target = Some(2);
                        }
                        "denyallow" => {
                            denyallow = DomainSet::parse(val, '|');
                            last_domain_target = Some(3);
                        }
                        "redirect" => {
                            redirect = Some(RedirectDirective::parse(val, false));
                        }
                        "redirect-rule" => {
                            redirect = Some(RedirectDirective::parse(val, true));
                        }
                        "removeparam" | "queryprune" => {
                            removeparam = Some(RemoveParamSpec::parse(Some(val))?);
                        }
                        "csp" => {
                            csp = Some(val.trim().to_string());
                        }
                        "header" => {
                            header = Some(HeaderCheck::parse(val)?);
                        }
                        _ => {}
                    }
                    continue;
                }

                // Gracefully support comma-separated domain continuations (e.g. `domain=a|b,~c`)
                if let Some(target_slot) = last_domain_target
                    && opt.contains('.')
                {
                    let extra = DomainSet::parse(opt, '|');
                    let dst = match target_slot {
                        1 => &mut domains,
                        2 => &mut to_domains,
                        _ => &mut denyallow,
                    };
                    dst.include.extend(extra.include);
                    dst.exclude.extend(extra.exclude);
                    dst.include.sort_unstable();
                    dst.include.dedup();
                    dst.exclude.sort_unstable();
                    dst.exclude.dedup();
                    continue;
                }
                last_domain_target = None;

                let o_lower = opt.to_ascii_lowercase();
                match o_lower.as_str() {
                    "important" => is_important = true,
                    "badfilter" => is_badfilter = true,
                    "match-case" => match_case = true,
                    "third-party" | "3p" => third_party = Some(true),
                    "~third-party" | "~3p" | "first-party" | "1p" => third_party = Some(false),
                    "removeparam" | "queryprune" => {
                        removeparam = Some(RemoveParamSpec::AllParams);
                    }
                    "generichide" | "ghide" => doc_exceptions.generichide = true,
                    "specifichide" | "shide" => doc_exceptions.specifichide = true,
                    "elemhide" | "ehide" => doc_exceptions.elemhide = true,
                    "document" | "doc" => {
                        doc_exceptions.document = true;
                        include_types |= ResourceTypeMask::DOCUMENT;
                    }
                    _ => {
                        if let Some(neg) = o_lower.strip_prefix('~') {
                            if let Some(flag) = ResourceTypeMask::from_option_token(neg) {
                                exclude_types |= flag;
                            }
                        } else if let Some(flag) = ResourceTypeMask::from_option_token(&o_lower) {
                            include_types |= flag;
                        }
                    }
                }
            }
        }

        let pattern = ShieldPattern::compile(pat_part, match_case)?;
        let action = if is_badfilter {
            RuleAction::BadFilter
        } else if is_exception {
            if let Some(ref rp) = removeparam {
                RuleAction::RemoveParam(rp.clone())
            } else if let Some(ref policy) = csp {
                RuleAction::Csp(policy.clone())
            } else if let Some(ref hdr) = header {
                RuleAction::HeaderBlock(hdr.clone())
            } else if is_important {
                RuleAction::AllowImportant
            } else {
                RuleAction::Allow
            }
        } else if let Some(ref redir) = redirect {
            RuleAction::Redirect {
                surrogate: redir.target.clone(),
                priority: redir.priority,
                rule_only: redir.rule_only,
            }
        } else if let Some(ref rp) = removeparam {
            RuleAction::RemoveParam(rp.clone())
        } else if let Some(ref policy) = csp {
            RuleAction::Csp(policy.clone())
        } else if let Some(ref hdr) = header {
            RuleAction::HeaderBlock(hdr.clone())
        } else if is_important {
            RuleAction::BlockImportant
        } else {
            RuleAction::Block
        };

        let canonical_key = build_canonical_badfilter_key(
            is_exception,
            pat_part,
            match_case,
            third_party,
            include_types,
            exclude_types,
            &domains,
            &to_domains,
            &denyallow,
            &redirect,
            &removeparam,
            &csp,
            is_important,
        );

        Ok(Some(Self {
            id: rule_id,
            raw: trimmed.to_string(),
            pattern_raw: pat_part.to_string(),
            pattern,
            is_exception,
            is_important,
            is_badfilter,
            match_case,
            third_party,
            include_types,
            exclude_types,
            domains,
            to_domains,
            denyallow,
            redirect,
            removeparam,
            csp,
            header,
            doc_exceptions,
            action,
            canonical_key,
        }))
    }

    /// Evaluates whether this rule matches the given `RequestContext`.
    pub fn matches_request(&self, ctx: &RequestContext<'_>, ps: &PublicSuffixMatcher) -> bool {
        if let Some(tp_req) = self.third_party
            && tp_req != ctx.is_third_party
        {
            return false;
        }
        if !ctx
            .resource_type
            .matches(self.include_types, self.exclude_types)
        {
            return false;
        }
        if !self.domains.is_empty() && !self.domains.matches_host(ctx.source_host, ps) {
            return false;
        }
        if !self.to_domains.is_empty() && !self.to_domains.matches_host(&ctx.url.host, ps) {
            return false;
        }
        if !self.denyallow.is_empty() && !self.denyallow.matches_denyallow(&ctx.url.host, ps) {
            return false;
        }
        self.pattern.matches_url(ctx.url)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_canonical_badfilter_key(
    is_exception: bool,
    pat_part: &str,
    match_case: bool,
    third_party: Option<bool>,
    include_types: u32,
    exclude_types: u32,
    domains: &DomainSet,
    to_domains: &DomainSet,
    denyallow: &DomainSet,
    redirect: &Option<RedirectDirective>,
    removeparam: &Option<RemoveParamSpec>,
    csp: &Option<String>,
    is_important: bool,
) -> String {
    let pat_norm = if match_case {
        pat_part.to_string()
    } else {
        pat_part.to_ascii_lowercase()
    };
    let tp_tag = match third_party {
        Some(true) => "3p",
        Some(false) => "1p",
        None => "any",
    };
    let redir_tag = redirect
        .as_ref()
        .map(|r| format!("{}:{}:{}", r.target, r.priority, r.rule_only))
        .unwrap_or_default();
    let rp_tag = removeparam
        .as_ref()
        .map(RemoveParamSpec::canonical)
        .unwrap_or_default();
    let csp_tag = csp.as_deref().unwrap_or_default();
    format!(
        "{}|{}|mc={}|tp={}|in={:#x}|ex={:#x}|dom={}|to={}|da={}|rd={}|rp={}|csp={}|imp={}",
        if is_exception { "@@" } else { "" },
        pat_norm,
        match_case,
        tp_tag,
        include_types,
        exclude_types,
        domains.canonical(),
        to_domains.canonical(),
        denyallow.canonical(),
        redir_tag,
        rp_tag,
        csp_tag,
        is_important
    )
}

fn contains_cosmetic_marker(line: &str) -> bool {
    // Check for cosmetic markers outside of regex/URL fragments.
    if line.starts_with("##")
        || line.starts_with("#@#")
        || line.starts_with("#?#")
        || line.starts_with("#@?#")
        || line.starts_with("#$#")
        || line.starts_with("#@$#")
    {
        return true;
    }
    if let Some(pos) = line
        .find("##")
        .or_else(|| line.find("#@#"))
        .or_else(|| line.find("#?#"))
        .or_else(|| line.find("#@?#"))
        .or_else(|| line.find("#$#"))
        .or_else(|| line.find("#@$#"))
    {
        let prefix = &line[..pos];
        return !prefix.contains("://") && !prefix.starts_with('/') && !prefix.contains('$');
    }
    false
}

fn split_pattern_and_options(body: &str) -> (&str, Option<&str>) {
    // If pattern is /regex/, scan past closing `/i?` before looking for `$`.
    // If `/` never closes (e.g. malformed `/unclosed[regex/$script` or path rule), fall back to 0.
    let bytes = body.as_bytes();
    let mut scan_from = 0usize;
    if body.starts_with('/') {
        let mut i = 1usize;
        let mut escaped = false;
        let mut in_class = false;
        while i < bytes.len() {
            let b = bytes[i];
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'[' {
                in_class = true;
            } else if b == b']' && in_class {
                in_class = false;
            } else if b == b'/' && !in_class {
                i += 1;
                if i < bytes.len() && bytes[i] == b'i' {
                    i += 1;
                }
                scan_from = i;
                break;
            }
            i += 1;
        }
    }
    if let Some(rel) = body[scan_from..].rfind('$') {
        let split_at = scan_from + rel;
        (&body[..split_at], Some(&body[split_at + 1..]))
    } else {
        (body, None)
    }
}

fn split_options_csv(opts: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = opts.as_bytes();
    let mut start = 0usize;
    let mut in_regex = false;
    let mut escaped = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'/' {
            in_regex = !in_regex;
        } else if b == b',' && !in_regex {
            parts.push(&opts[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    if start <= opts.len() {
        parts.push(&opts[start..]);
    }
    parts
}

/// Prepared request context passed to `ShieldFilterEngine`.
#[derive(Debug, Clone)]
pub struct RequestContext<'a> {
    pub url: &'a ParsedUrlView,
    pub source_host: &'a str,
    pub resource_type: ResourceTypeMask,
    pub is_third_party: bool,
}

impl<'a> RequestContext<'a> {
    /// Builds a `RequestContext`, automatically evaluating third-party status via `PublicSuffixMatcher`.
    pub fn build(
        url: &'a ParsedUrlView,
        source_host: &'a str,
        resource_type: ResourceTypeMask,
        ps: &PublicSuffixMatcher,
    ) -> Self {
        let is_third_party = ps.is_third_party(&url.host, source_host);
        Self {
            url,
            source_host,
            resource_type,
            is_third_party,
        }
    }
}

/// Final evaluation outcome of `ShieldFilterEngine::evaluate_request`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MatchDecision {
    pub matched: bool,
    pub blocked: bool,
    pub exception: bool,
    pub important: bool,
    pub redirect_surrogate: Option<String>,
    pub matched_rule: Option<String>,
    pub exception_rule: Option<String>,
    pub document_exceptions: DocumentExceptionFlags,
}

/// Compilation diagnostics and memory telemetry for `ShieldFilterEngine`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShieldEngineStats {
    pub total_network_rules: usize,
    pub active_block_rules: usize,
    pub active_important_rules: usize,
    pub active_exception_rules: usize,
    pub active_redirect_rules: usize,
    pub active_removeparam_rules: usize,
    pub active_csp_rules: usize,
    pub active_header_rules: usize,
    pub badfilter_disabled_count: usize,
    pub bloom_memory_bytes: usize,
    pub bloom_total_bits: usize,
}

/// High-throughput compiled network filter engine backed by `BlockedBloomFilter256`
/// and `FilterTokenIndex` partitions with full uBO precedence semantics.
#[derive(Debug, Clone)]
pub struct ShieldFilterEngine {
    ps: PublicSuffixMatcher,
    rules: Vec<NetworkRule>,
    disabled_rules: Vec<bool>,
    badfilter_keys: HashSet<String>,
    important_block_index: FilterTokenIndex,
    important_exception_index: FilterTokenIndex,
    exception_index: FilterTokenIndex,
    block_index: FilterTokenIndex,
    redirect_index: FilterTokenIndex,
    removeparam_index: FilterTokenIndex,
    removeparam_exception_index: FilterTokenIndex,
    csp_index: FilterTokenIndex,
    csp_exception_index: FilterTokenIndex,
    header_index: FilterTokenIndex,
    header_exception_index: FilterTokenIndex,
    compiled: bool,
    badfilter_disabled_count: usize,
}

impl Default for ShieldFilterEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ShieldFilterEngine {
    /// Creates an empty `ShieldFilterEngine`.
    pub fn new() -> Self {
        Self {
            ps: PublicSuffixMatcher::new(),
            rules: Vec::new(),
            disabled_rules: Vec::new(),
            badfilter_keys: HashSet::new(),
            important_block_index: FilterTokenIndex::new(),
            important_exception_index: FilterTokenIndex::new(),
            exception_index: FilterTokenIndex::new(),
            block_index: FilterTokenIndex::new(),
            redirect_index: FilterTokenIndex::new(),
            removeparam_index: FilterTokenIndex::new(),
            removeparam_exception_index: FilterTokenIndex::new(),
            csp_index: FilterTokenIndex::new(),
            csp_exception_index: FilterTokenIndex::new(),
            header_index: FilterTokenIndex::new(),
            header_exception_index: FilterTokenIndex::new(),
            compiled: false,
            badfilter_disabled_count: 0,
        }
    }

    /// Returns a reference to the internal `PublicSuffixMatcher`.
    pub fn public_suffix_matcher(&self) -> &PublicSuffixMatcher {
        &self.ps
    }

    /// Parses and stages a single network filter line. Call `compile()` after batch loading.
    pub fn add_rule_line(&mut self, line: &str) -> Result<bool, RegexCompileError> {
        let next_id = self.rules.len();
        let Some(rule) = NetworkRule::parse(line, next_id)? else {
            return Ok(false);
        };
        if rule.is_badfilter {
            self.badfilter_keys.insert(rule.canonical_key.clone());
        }
        self.rules.push(rule);
        self.compiled = false;
        Ok(true)
    }

    /// Parses a multi-line filter list, ignoring invalid lines while counting compiled rules,
    /// then automatically invokes `compile()`.
    pub fn load_filter_list(&mut self, list_text: &str) -> usize {
        let mut added = 0usize;
        for line in list_text.lines() {
            if let Ok(true) = self.add_rule_line(line) {
                added += 1;
            }
        }
        self.compile();
        added
    }

    /// Compiles `$badfilter` suppressions, token indexes, and 256-bit blocked Bloom filters.
    pub fn compile(&mut self) {
        self.disabled_rules = vec![false; self.rules.len()];
        let mut disabled_count = 0usize;

        let mut important_blocks = Vec::new();
        let mut important_exceptions = Vec::new();
        let mut exceptions = Vec::new();
        let mut blocks = Vec::new();
        let mut redirects = Vec::new();
        let mut removeparams = Vec::new();
        let mut removeparam_ex = Vec::new();
        let mut csps = Vec::new();
        let mut csp_ex = Vec::new();
        let mut headers = Vec::new();
        let mut header_ex = Vec::new();

        for (idx, rule) in self.rules.iter().enumerate() {
            if rule.is_badfilter {
                self.disabled_rules[idx] = true;
                continue;
            }
            if self.badfilter_keys.contains(&rule.canonical_key) {
                self.disabled_rules[idx] = true;
                disabled_count += 1;
                continue;
            }

            let entry = (
                idx,
                rule.pattern_raw.as_str(),
                rule.pattern.anchor_domain(),
            );
            match &rule.action {
                RuleAction::BadFilter => {}
                RuleAction::AllowImportant => important_exceptions.push(entry),
                RuleAction::Allow => exceptions.push(entry),
                RuleAction::BlockImportant => important_blocks.push(entry),
                RuleAction::Block => blocks.push(entry),
                RuleAction::Redirect { .. } => redirects.push(entry),
                RuleAction::RemoveParam(_) => {
                    if rule.is_exception {
                        removeparam_ex.push(entry);
                    } else {
                        removeparams.push(entry);
                    }
                }
                RuleAction::Csp(_) => {
                    if rule.is_exception {
                        csp_ex.push(entry);
                    } else {
                        csps.push(entry);
                    }
                }
                RuleAction::HeaderBlock(_) => {
                    if rule.is_exception {
                        header_ex.push(entry);
                    } else {
                        headers.push(entry);
                    }
                }
            }
        }

        self.badfilter_disabled_count = disabled_count;
        self.important_block_index = FilterTokenIndex::build(important_blocks);
        self.important_exception_index = FilterTokenIndex::build(important_exceptions);
        self.exception_index = FilterTokenIndex::build(exceptions);
        self.block_index = FilterTokenIndex::build(blocks);
        self.redirect_index = FilterTokenIndex::build(redirects);
        self.removeparam_index = FilterTokenIndex::build(removeparams);
        self.removeparam_exception_index = FilterTokenIndex::build(removeparam_ex);
        self.csp_index = FilterTokenIndex::build(csps);
        self.csp_exception_index = FilterTokenIndex::build(csp_ex);
        self.header_index = FilterTokenIndex::build(headers);
        self.header_exception_index = FilterTokenIndex::build(header_ex);
        self.compiled = true;
    }

    fn prepare_lookup_keys(url: &ParsedUrlView) -> (Vec<u64>, Vec<u64>) {
        let url_tokens = extract_url_tokens(&url.raw);
        let host_ancestors = PublicSuffixMatcher::host_ancestors(&url.host)
            .into_iter()
            .map(|h| fnv1a_64_lower(h.as_bytes()))
            .collect();
        (url_tokens, host_ancestors)
    }

    fn first_matching_rule<'a>(
        &'a self,
        index: &FilterTokenIndex,
        url_tokens: &[u64],
        host_hashes: &[u64],
        ctx: &RequestContext<'_>,
        scratch: &mut Vec<usize>,
    ) -> Option<&'a NetworkRule> {
        index.collect_candidates(url_tokens, host_hashes, scratch);
        for &idx in scratch.iter() {
            if self.disabled_rules.get(idx).copied().unwrap_or(true) {
                continue;
            }
            let rule = &self.rules[idx];
            if rule.matches_request(ctx, &self.ps) {
                return Some(rule);
            }
        }
        None
    }

    /// Evaluates a network request with full uBO precedence:
    /// 1. `@@...$important` exceptions
    /// 2. `...$important` block rules (override normal `@@` exceptions)
    /// 3. Normal `@@` exceptions (suppress normal blocks & `$redirect=` rules)
    /// 4. `$redirect=` / `$redirect-rule=` rules (by highest priority; `redirect-rule` requires a matching block rule)
    /// 5. Normal block rules
    pub fn evaluate_request(&self, ctx: &RequestContext<'_>) -> MatchDecision {
        if !self.compiled {
            return MatchDecision::default();
        }
        let (url_tokens, host_hashes) = Self::prepare_lookup_keys(ctx.url);
        let mut scratch = Vec::with_capacity(32);

        // 1. Important exceptions
        if let Some(ex) = self.first_matching_rule(
            &self.important_exception_index,
            &url_tokens,
            &host_hashes,
            ctx,
            &mut scratch,
        ) {
            return MatchDecision {
                matched: true,
                blocked: false,
                exception: true,
                important: true,
                redirect_surrogate: None,
                matched_rule: None,
                exception_rule: Some(ex.raw.clone()),
                document_exceptions: ex.doc_exceptions,
            };
        }

        // 2. Important blocks override non-important @@ exceptions
        if let Some(blk) = self.first_matching_rule(
            &self.important_block_index,
            &url_tokens,
            &host_hashes,
            ctx,
            &mut scratch,
        ) {
            return MatchDecision {
                matched: true,
                blocked: true,
                exception: false,
                important: true,
                redirect_surrogate: None,
                matched_rule: Some(blk.raw.clone()),
                exception_rule: None,
                document_exceptions: DocumentExceptionFlags::default(),
            };
        }

        // 3. Standard @@ exceptions
        if let Some(ex) = self.first_matching_rule(
            &self.exception_index,
            &url_tokens,
            &host_hashes,
            ctx,
            &mut scratch,
        ) {
            return MatchDecision {
                matched: true,
                blocked: false,
                exception: true,
                important: false,
                redirect_surrogate: None,
                matched_rule: None,
                exception_rule: Some(ex.raw.clone()),
                document_exceptions: ex.doc_exceptions,
            };
        }

        // 4. Evaluate normal block rules first so `$redirect-rule=` knows if request is blocked
        let normal_block = self.first_matching_rule(
            &self.block_index,
            &url_tokens,
            &host_hashes,
            ctx,
            &mut scratch,
        );

        // 5. Evaluate `$redirect=` and `$redirect-rule=` candidates, choosing highest priority
        self.redirect_index
            .collect_candidates(&url_tokens, &host_hashes, &mut scratch);
        let mut best_redir: Option<(i32, &NetworkRule, &str)> = None;
        for &idx in &scratch {
            if self.disabled_rules.get(idx).copied().unwrap_or(true) {
                continue;
            }
            let rule = &self.rules[idx];
            if let RuleAction::Redirect {
                ref surrogate,
                priority,
                rule_only,
            } = rule.action
            {
                if rule_only && normal_block.is_none() {
                    continue;
                }
                if rule.matches_request(ctx, &self.ps)
                    && best_redir
                        .as_ref()
                        .is_none_or(|&(best_p, _, _)| priority > best_p)
                {
                    best_redir = Some((priority, rule, surrogate.as_str()));
                }
            }
        }

        if let Some((_, rule, surrogate)) = best_redir {
            return MatchDecision {
                matched: true,
                blocked: true,
                exception: false,
                important: false,
                redirect_surrogate: Some(surrogate.to_string()),
                matched_rule: Some(rule.raw.clone()),
                exception_rule: None,
                document_exceptions: DocumentExceptionFlags::default(),
            };
        }

        if let Some(blk) = normal_block {
            return MatchDecision {
                matched: true,
                blocked: true,
                exception: false,
                important: false,
                redirect_surrogate: None,
                matched_rule: Some(blk.raw.clone()),
                exception_rule: None,
                document_exceptions: DocumentExceptionFlags::default(),
            };
        }

        MatchDecision::default()
    }

    /// Collects active `$removeparam` specifications applicable to `ctx` (respecting `@@` `$removeparam` exceptions).
    pub fn matching_removeparam_specs(&self, ctx: &RequestContext<'_>) -> Vec<RemoveParamSpec> {
        if !self.compiled {
            return Vec::new();
        }
        let (url_tokens, host_hashes) = Self::prepare_lookup_keys(ctx.url);
        let mut scratch = Vec::with_capacity(16);

        let mut excluded: Vec<RemoveParamSpec> = Vec::new();
        self.removeparam_exception_index
            .collect_candidates(&url_tokens, &host_hashes, &mut scratch);
        for &idx in &scratch {
            if self.disabled_rules.get(idx).copied().unwrap_or(true) {
                continue;
            }
            let rule = &self.rules[idx];
            if let RuleAction::RemoveParam(ref spec) = rule.action
                && rule.matches_request(ctx, &self.ps)
            {
                if matches!(spec, RemoveParamSpec::AllParams) {
                    return Vec::new();
                }
                excluded.push(spec.clone());
            }
        }

        let mut active = Vec::new();
        self.removeparam_index
            .collect_candidates(&url_tokens, &host_hashes, &mut scratch);
        for &idx in &scratch {
            if self.disabled_rules.get(idx).copied().unwrap_or(true) {
                continue;
            }
            let rule = &self.rules[idx];
            if let RuleAction::RemoveParam(ref spec) = rule.action
                && rule.matches_request(ctx, &self.ps)
                && !excluded
                    .iter()
                    .any(|ex| ex.canonical() == spec.canonical())
            {
                active.push(spec.clone());
            }
        }
        active
    }

    /// Evaluates `$csp=` directives to inject on a document/subdocument request.
    pub fn evaluate_csp_directives(&self, ctx: &RequestContext<'_>) -> Vec<String> {
        if !self.compiled {
            return Vec::new();
        }
        let (url_tokens, host_hashes) = Self::prepare_lookup_keys(ctx.url);
        let mut scratch = Vec::with_capacity(16);

        let mut suppressed: HashSet<String> = HashSet::new();
        let mut suppress_all = false;
        self.csp_exception_index
            .collect_candidates(&url_tokens, &host_hashes, &mut scratch);
        for &idx in &scratch {
            if self.disabled_rules.get(idx).copied().unwrap_or(true) {
                continue;
            }
            let rule = &self.rules[idx];
            if let RuleAction::Csp(ref policy) = rule.action
                && rule.matches_request(ctx, &self.ps)
            {
                if policy.is_empty() {
                    suppress_all = true;
                } else {
                    suppressed.insert(policy.clone());
                }
            }
        }
        if suppress_all {
            return Vec::new();
        }

        let mut out = Vec::new();
        self.csp_index
            .collect_candidates(&url_tokens, &host_hashes, &mut scratch);
        for &idx in &scratch {
            if self.disabled_rules.get(idx).copied().unwrap_or(true) {
                continue;
            }
            let rule = &self.rules[idx];
            if let RuleAction::Csp(ref policy) = rule.action
                && rule.matches_request(ctx, &self.ps)
                && !suppressed.contains(policy)
            {
                out.push(policy.clone());
            }
        }
        out
    }

    /// Evaluates `$header=` rules against response headers. Returns matching rule string if blocked.
    pub fn evaluate_response_headers(
        &self,
        ctx: &RequestContext<'_>,
        headers: &[(String, String)],
    ) -> Option<String> {
        if !self.compiled {
            return None;
        }
        let (url_tokens, host_hashes) = Self::prepare_lookup_keys(ctx.url);
        let mut scratch = Vec::with_capacity(16);

        self.header_exception_index
            .collect_candidates(&url_tokens, &host_hashes, &mut scratch);
        for &idx in &scratch {
            if self.disabled_rules.get(idx).copied().unwrap_or(true) {
                continue;
            }
            let rule = &self.rules[idx];
            if let RuleAction::HeaderBlock(ref check) = rule.action
                && rule.matches_request(ctx, &self.ps)
                && check.matches_headers(headers)
            {
                return None;
            }
        }

        self.header_index
            .collect_candidates(&url_tokens, &host_hashes, &mut scratch);
        for &idx in &scratch {
            if self.disabled_rules.get(idx).copied().unwrap_or(true) {
                continue;
            }
            let rule = &self.rules[idx];
            if let RuleAction::HeaderBlock(ref check) = rule.action
                && rule.matches_request(ctx, &self.ps)
                && check.matches_headers(headers)
            {
                return Some(rule.raw.clone());
            }
        }
        None
    }

    /// Returns diagnostic and memory statistics for the compiled engine.
    pub fn stats(&self) -> ShieldEngineStats {
        let bloom_memory_bytes = self.important_block_index.bloom_filter().memory_bytes()
            + self.important_exception_index.bloom_filter().memory_bytes()
            + self.exception_index.bloom_filter().memory_bytes()
            + self.block_index.bloom_filter().memory_bytes()
            + self.redirect_index.bloom_filter().memory_bytes()
            + self.removeparam_index.bloom_filter().memory_bytes()
            + self.csp_index.bloom_filter().memory_bytes()
            + self.header_index.bloom_filter().memory_bytes();
        let bloom_total_bits = self.important_block_index.bloom_filter().total_bits()
            + self.important_exception_index.bloom_filter().total_bits()
            + self.exception_index.bloom_filter().total_bits()
            + self.block_index.bloom_filter().total_bits()
            + self.redirect_index.bloom_filter().total_bits()
            + self.removeparam_index.bloom_filter().total_bits()
            + self.csp_index.bloom_filter().total_bits()
            + self.header_index.bloom_filter().total_bits();
        ShieldEngineStats {
            total_network_rules: self.rules.len(),
            active_block_rules: self.block_index.indexed_rule_count(),
            active_important_rules: self.important_block_index.indexed_rule_count(),
            active_exception_rules: self.exception_index.indexed_rule_count()
                + self.important_exception_index.indexed_rule_count(),
            active_redirect_rules: self.redirect_index.indexed_rule_count(),
            active_removeparam_rules: self.removeparam_index.indexed_rule_count(),
            active_csp_rules: self.csp_index.indexed_rule_count(),
            active_header_rules: self.header_index.indexed_rule_count(),
            badfilter_disabled_count: self.badfilter_disabled_count,
            bloom_memory_bytes,
            bloom_total_bits,
        }
    }
}

// ============================================================================
// 6. Cosmetic Rules & Procedural CSS Filter Engine
// ============================================================================

/// Kind of cosmetic / procedural / scriptlet rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CosmeticRuleKind {
    /// Standard CSS hiding (`##selector`).
    Hide,
    /// Cosmetic hiding exception (`#@#selector`).
    Exception,
    /// Inline CSS style injection (`##selector:style(...)`).
    StyleInject { css_body: String },
    /// Scriptlet injection (`##+js(name, arg1, ...)`).
    Scriptlet { name: String, args: Vec<String> },
    /// Scriptlet exception (`#@#+js(name, arg1, ...)`).
    ScriptletException { name: String, args: Vec<String> },
    /// Procedural DOM filter (`##selector:has(...):has-text(...)`).
    Procedural(ProceduralSelector),
    /// Exception for a procedural filter (`#@#...` or `#@?#...`).
    ProceduralException(ProceduralSelector),
    /// Direct DOM element removal (`##selector:remove()`).
    RemoveElement(ProceduralSelector),
    /// Attribute stripping (`##selector:remove-attr(attr)`).
    RemoveAttr {
        selector: ProceduralSelector,
        attr_name: String,
    },
    /// Class stripping (`##selector:remove-class(cls)`).
    RemoveClass {
        selector: ProceduralSelector,
        class_name: String,
    },
}

/// Matcher for string literal or `/regex/` inside procedural filters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextPattern {
    Literal(String),
    Regex(ShieldRegex),
}

impl TextPattern {
    /// Parses either `/regex/i?` or a plain literal (optionally quoted).
    pub fn parse(raw: &str) -> Result<Self, RegexCompileError> {
        let trimmed = raw.trim();
        let unquoted = strip_matching_quotes(trimmed);
        if unquoted.starts_with('/')
            && unquoted.len() >= 2
            && (unquoted.ends_with('/') || unquoted.ends_with("/i"))
        {
            let (body, ci) = if let Some(s) = unquoted.strip_suffix("/i") {
                (&s[1..], true)
            } else {
                (&unquoted[1..unquoted.len() - 1], false)
            };
            Ok(Self::Regex(ShieldRegex::compile(body, ci)?))
        } else {
            Ok(Self::Literal(unquoted.to_string()))
        }
    }

    /// Evaluates whether `haystack` satisfies this pattern.
    pub fn matches(&self, haystack: &str) -> bool {
        match self {
            Self::Literal(sub) => haystack.contains(sub.as_str()),
            Self::Regex(re) => re.is_match(haystack),
        }
    }
}

/// Target for `:matches-css*` procedural filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CssMatchTarget {
    Element,
    Before,
    After,
}

/// Single step in a `ProceduralSelector` evaluation chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProceduralStep {
    /// Base CSS selector filter (e.g. `div.card > span[data-ad]`).
    CssBase(String),
    /// `:has(selector_list)`: matches elements containing at least one matching descendant/relative.
    Has(Vec<ProceduralSelector>),
    /// `:not(selector_list)`: keeps elements that do NOT match any inner selector.
    Not(Vec<ProceduralSelector>),
    /// `:is(selector_list)` / `:where(selector_list)`: keeps elements matching any inner selector.
    MatchesAny(Vec<ProceduralSelector>),
    /// `:has-text(pattern)`: keeps elements whose aggregated text content matches pattern.
    HasText(TextPattern),
    /// `:matches-css(prop: pattern)` / `-before` / `-after`.
    MatchesCss {
        target: CssMatchTarget,
        property: String,
        pattern: TextPattern,
    },
    /// `:matches-attr(attr[=pattern])` or `:matches-attr(/regex/)`.
    MatchesAttr {
        name_pattern: TextPattern,
        value_pattern: Option<TextPattern>,
    },
    /// `:matches-path(pattern)`: matches against current page URL path + query.
    MatchesPath(TextPattern),
    /// `:min-text-length(N)`: keeps elements whose text length >= `N` characters.
    MinTextLength(usize),
    /// `:upward(N)`: jumps `N` ancestor levels up from each matched element.
    UpwardSteps(usize),
    /// `:upward(selector)`: jumps to the closest ancestor matching `selector`.
    UpwardSelector(Box<ProceduralSelector>),
    /// `:xpath(expr)`: evaluates basic XPath predicates relative to current nodes or document.
    XPath(String),
}

/// Action suffix attached to a procedural rule (`:style(...)`, `:remove()`, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProceduralAction {
    Hide,
    Style(String),
    Remove,
    RemoveAttr(String),
    RemoveClass(String),
}

/// Compiled uBlock Origin / AdGuard procedural selector chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProceduralSelector {
    pub raw: String,
    pub steps: Vec<ProceduralStep>,
    pub action: ProceduralAction,
}

impl ProceduralSelector {
    /// Parses a selector string possibly containing `:has()`, `:has-text()`, `:upward()`,
    /// `:matches-css()`, `:not()`, `:min-text-length()`, `:matches-attr()`, `:matches-path()`,
    /// `:xpath()`, `:style()`, `:remove()`, `:remove-attr()`, `:remove-class()`.
    pub fn parse(raw_selector: &str) -> Result<Self, RegexCompileError> {
        let trimmed = raw_selector.trim();
        let mut steps = Vec::new();
        let mut action = ProceduralAction::Hide;
        let mut idx = 0usize;
        let mut base_start = 0usize;
        let bytes = trimmed.as_bytes();

        while idx < bytes.len() {
            if bytes[idx] == b'\\' {
                idx += 2;
                continue;
            }
            if bytes[idx] == b'"' || bytes[idx] == b'\'' {
                idx = skip_quoted(trimmed, idx);
                continue;
            }
            if bytes[idx] == b'[' {
                idx = skip_balanced(trimmed, idx, b'[', b']');
                continue;
            }
            if bytes[idx] == b':' {
                let rest = &trimmed[idx..];
                if let Some((op_name, arg_opt, consumed)) = try_parse_procedural_op(rest) {
                    let prefix = trimmed[base_start..idx].trim();
                    if !prefix.is_empty() {
                        steps.push(ProceduralStep::CssBase(prefix.to_string()));
                    }
                    match op_name {
                        "has" => {
                            let inner = parse_selector_list_args(arg_opt.unwrap_or_default())?;
                            steps.push(ProceduralStep::Has(inner));
                        }
                        "not" => {
                            let inner = parse_selector_list_args(arg_opt.unwrap_or_default())?;
                            steps.push(ProceduralStep::Not(inner));
                        }
                        "is" | "where" => {
                            let inner = parse_selector_list_args(arg_opt.unwrap_or_default())?;
                            steps.push(ProceduralStep::MatchesAny(inner));
                        }
                        "has-text" => {
                            let pat = TextPattern::parse(arg_opt.unwrap_or_default())?;
                            steps.push(ProceduralStep::HasText(pat));
                        }
                        "matches-css" | "matches-css-before" | "matches-css-after" => {
                            let target = match op_name {
                                "matches-css-before" => CssMatchTarget::Before,
                                "matches-css-after" => CssMatchTarget::After,
                                _ => CssMatchTarget::Element,
                            };
                            let arg = arg_opt.unwrap_or_default();
                            let (prop, val) = arg.split_once(':').ok_or(RegexCompileError {
                                message: "matches-css requires 'property: value'".to_string(),
                                position: idx,
                            })?;
                            steps.push(ProceduralStep::MatchesCss {
                                target,
                                property: prop.trim().to_ascii_lowercase(),
                                pattern: TextPattern::parse(val.trim())?,
                            });
                        }
                        "matches-attr" => {
                            let arg = arg_opt.unwrap_or_default().trim();
                            if let Some((n, v)) = arg.split_once('=') {
                                steps.push(ProceduralStep::MatchesAttr {
                                    name_pattern: TextPattern::parse(n.trim())?,
                                    value_pattern: Some(TextPattern::parse(v.trim())?),
                                });
                            } else {
                                steps.push(ProceduralStep::MatchesAttr {
                                    name_pattern: TextPattern::parse(arg)?,
                                    value_pattern: None,
                                });
                            }
                        }
                        "matches-path" => {
                            let pat = TextPattern::parse(arg_opt.unwrap_or_default())?;
                            steps.push(ProceduralStep::MatchesPath(pat));
                        }
                        "min-text-length" => {
                            let n = arg_opt
                                .unwrap_or("0")
                                .trim()
                                .parse::<usize>()
                                .map_err(|_| RegexCompileError {
                                    message: "min-text-length expects unsigned integer".to_string(),
                                    position: idx,
                                })?;
                            steps.push(ProceduralStep::MinTextLength(n));
                        }
                        "upward" => {
                            let arg = arg_opt.unwrap_or("1").trim();
                            if let Ok(levels) = arg.parse::<usize>() {
                                steps.push(ProceduralStep::UpwardSteps(levels));
                            } else {
                                let inner = ProceduralSelector::parse(arg)?;
                                steps.push(ProceduralStep::UpwardSelector(Box::new(inner)));
                            }
                        }
                        "xpath" => {
                            steps.push(ProceduralStep::XPath(
                                arg_opt.unwrap_or_default().trim().to_string(),
                            ));
                        }
                        "style" => {
                            action = ProceduralAction::Style(
                                arg_opt.unwrap_or_default().trim().to_string(),
                            );
                        }
                        "remove" => {
                            action = ProceduralAction::Remove;
                        }
                        "remove-attr" => {
                            action = ProceduralAction::RemoveAttr(
                                strip_matching_quotes(arg_opt.unwrap_or_default().trim())
                                    .to_string(),
                            );
                        }
                        "remove-class" => {
                            action = ProceduralAction::RemoveClass(
                                strip_matching_quotes(arg_opt.unwrap_or_default().trim())
                                    .to_string(),
                            );
                        }
                        _ => {}
                    }
                    idx += consumed;
                    base_start = idx;
                    continue;
                }
            }
            idx += 1;
        }

        let tail = trimmed[base_start..].trim();
        if !tail.is_empty() {
            steps.push(ProceduralStep::CssBase(tail.to_string()));
        }

        Ok(Self {
            raw: trimmed.to_string(),
            steps,
            action,
        })
    }

    /// Returns `true` if this selector uses any procedural pseudo-class beyond standard CSS.
    pub fn is_procedural(&self) -> bool {
        self.steps
            .iter()
            .any(|s| !matches!(s, ProceduralStep::CssBase(_)))
            || !matches!(self.action, ProceduralAction::Hide)
    }
}

fn try_parse_procedural_op(slice: &str) -> Option<(&'static str, Option<&str>, usize)> {
    const OPS: &[&str] = &[
        "matches-css-before",
        "matches-css-after",
        "matches-css",
        "matches-attr",
        "matches-path",
        "min-text-length",
        "has-text",
        "remove-attr",
        "remove-class",
        "remove",
        "upward",
        "xpath",
        "style",
        "where",
        "has",
        "not",
        "is",
    ];
    let after_colon = slice.strip_prefix(':')?;
    for &op in OPS {
        if let Some(after_op) = after_colon.strip_prefix(op)
            && after_op.starts_with('(')
        {
            let paren_rel = 1 + op.len();
            let end_idx = skip_balanced_parens_with_regex(slice, paren_rel);
            let inner = &slice[paren_rel + 1..end_idx.saturating_sub(1)];
            return Some((op, Some(inner), end_idx));
        }
    }
    None
}

fn skip_quoted(s: &str, start: usize) -> usize {
    let bytes = s.as_bytes();
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_balanced(s: &str, start: usize, open: u8, close: u8) -> usize {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            i = skip_quoted(s, i);
            continue;
        }
        if bytes[i] == open {
            depth += 1;
        } else if bytes[i] == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return i + 1;
            }
        }
        i += 1;
    }
    bytes.len()
}

fn skip_balanced_parens_with_regex(s: &str, start: usize) -> usize {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut i = start;
    let mut in_regex = false;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if !in_regex && (bytes[i] == b'"' || bytes[i] == b'\'') {
            i = skip_quoted(s, i);
            continue;
        }
        if bytes[i] == b'/' && (i == start + 1 || in_regex) {
            in_regex = !in_regex;
            i += 1;
            continue;
        }
        if !in_regex {
            if bytes[i] == b'(' {
                depth += 1;
            } else if bytes[i] == b')' {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return i + 1;
                }
            }
        }
        i += 1;
    }
    bytes.len()
}

fn parse_selector_list_args(raw: &str) -> Result<Vec<ProceduralSelector>, RegexCompileError> {
    let mut parts = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            i = skip_quoted(raw, i);
            continue;
        }
        match bytes[i] {
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b',' if paren_depth == 0 && bracket_depth == 0 => {
                let slice = raw[start..i].trim();
                if !slice.is_empty() {
                    parts.push(ProceduralSelector::parse(slice)?);
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = raw[start..].trim();
    if !tail.is_empty() {
        parts.push(ProceduralSelector::parse(tail)?);
    }
    Ok(parts)
}

fn strip_matching_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"'))
            || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

/// Parsed cosmetic, procedural, style-injection, or scriptlet rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CosmeticRule {
    pub raw: String,
    pub domains: DomainSet,
    pub selector_raw: String,
    pub kind: CosmeticRuleKind,
}

impl CosmeticRule {
    /// Parses a cosmetic filter line (`##`, `#@#`, `#?#`, `#@?#`, `#$#`, `#@$#`).
    pub fn parse(line: &str) -> Result<Option<Self>, RegexCompileError> {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('!') || trimmed.starts_with('[') {
            return Ok(None);
        }

        let markers = [
            ("#@?#", true, true),
            ("#@#", true, false),
            ("#@$#", true, true),
            ("#?#", false, true),
            ("#$#", false, true),
            ("##", false, false),
        ];

        let mut found: Option<(usize, &str, bool, bool)> = None;
        for &(m, is_ex, _is_ext) in &markers {
            if let Some(pos) = trimmed.find(m) {
                let prefix = &trimmed[..pos];
                if !prefix.contains("://") && !prefix.starts_with('/') {
                    found = Some((pos, m, is_ex, _is_ext));
                    break;
                }
            }
        }

        let Some((pos, marker, is_exception, _is_ext)) = found else {
            return Ok(None);
        };

        let domains = DomainSet::parse(&trimmed[..pos], ',');
        let body = trimmed[pos + marker.len()..].trim();
        if body.is_empty() {
            return Ok(None);
        }

        if let Some(inner_js) = body.strip_prefix("+js(").and_then(|s| s.strip_suffix(')')) {
            let parts: Vec<String> = split_scriptlet_args(inner_js);
            let name = parts.first().cloned().unwrap_or_default();
            let args = parts.into_iter().skip(1).collect();
            let kind = if is_exception {
                CosmeticRuleKind::ScriptletException { name, args }
            } else {
                CosmeticRuleKind::Scriptlet { name, args }
            };
            return Ok(Some(Self {
                raw: trimmed.to_string(),
                domains,
                selector_raw: body.to_string(),
                kind,
            }));
        }

        let proc_sel = ProceduralSelector::parse(body)?;
        let kind = if is_exception {
            if proc_sel.is_procedural() {
                CosmeticRuleKind::ProceduralException(proc_sel)
            } else {
                CosmeticRuleKind::Exception
            }
        } else {
            match &proc_sel.action {
                ProceduralAction::Style(css) => CosmeticRuleKind::StyleInject {
                    css_body: format!("{} {{ {} }}", extract_base_css_for_style(body), css),
                },
                ProceduralAction::Remove => CosmeticRuleKind::RemoveElement(proc_sel),
                ProceduralAction::RemoveAttr(attr) => CosmeticRuleKind::RemoveAttr {
                    attr_name: attr.clone(),
                    selector: proc_sel,
                },
                ProceduralAction::RemoveClass(cls) => CosmeticRuleKind::RemoveClass {
                    class_name: cls.clone(),
                    selector: proc_sel,
                },
                ProceduralAction::Hide => {
                    if proc_sel.is_procedural() {
                        CosmeticRuleKind::Procedural(proc_sel)
                    } else {
                        CosmeticRuleKind::Hide
                    }
                }
            }
        };

        Ok(Some(Self {
            raw: trimmed.to_string(),
            domains,
            selector_raw: body.to_string(),
            kind,
        }))
    }

    /// Returns `true` if this rule has no domain restrictions.
    pub fn is_generic(&self) -> bool {
        self.domains.include.is_empty()
    }
}

fn extract_base_css_for_style(body: &str) -> &str {
    body.rfind(":style(")
        .map(|pos| body[..pos].trim())
        .unwrap_or(body)
}

fn split_scriptlet_args(inner: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            in_quote = Some(ch);
        } else if ch == ',' {
            out.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let tail = cur.trim();
    if !tail.is_empty() {
        out.push(tail.to_string());
    }
    out
}

/// Lightweight virtual DOM node for pure-Rust procedural selector evaluation (`:has()`,
/// `:has-text()`, `:upward()`, `:matches-css()`, `:not()`, `:min-text-length()`).
#[derive(Debug, Clone, Default)]
pub struct DomNode {
    pub id: usize,
    pub tag: String,
    pub elem_id: Option<String>,
    pub classes: Vec<String>,
    pub attributes: BTreeMap<String, String>,
    pub text: String,
    pub computed_styles: BTreeMap<String, String>,
    pub before_styles: BTreeMap<String, String>,
    pub after_styles: BTreeMap<String, String>,
    pub children: Vec<DomNode>,
}

impl DomNode {
    /// Creates a new virtual DOM node with tag name and unique numeric ID.
    pub fn new(id: usize, tag: &str) -> Self {
        Self {
            id,
            tag: tag.to_ascii_lowercase(),
            ..Self::default()
        }
    }

    /// Builder helper to set DOM `id="..."` attribute.
    pub fn with_elem_id(mut self, elem_id: &str) -> Self {
        self.elem_id = Some(elem_id.to_string());
        self.attributes
            .insert("id".to_string(), elem_id.to_string());
        self
    }

    /// Builder helper to add CSS class tokens.
    pub fn with_classes(mut self, classes: &[&str]) -> Self {
        for &c in classes {
            self.classes.push(c.to_string());
        }
        self.attributes
            .insert("class".to_string(), self.classes.join(" "));
        self
    }

    /// Builder helper to insert an attribute.
    pub fn with_attr(mut self, key: &str, val: &str) -> Self {
        self.attributes.insert(key.to_string(), val.to_string());
        self
    }

    /// Builder helper to set node text content.
    pub fn with_text(mut self, text: &str) -> Self {
        self.text = text.to_string();
        self
    }

    /// Builder helper to set a computed CSS property.
    pub fn with_style(mut self, prop: &str, val: &str) -> Self {
        self.computed_styles
            .insert(prop.to_ascii_lowercase(), val.to_string());
        self
    }

    /// Builder helper to set a `::before` pseudo-element computed CSS property.
    pub fn with_before_style(mut self, prop: &str, val: &str) -> Self {
        self.before_styles
            .insert(prop.to_ascii_lowercase(), val.to_string());
        self
    }

    /// Builder helper to set an `::after` pseudo-element computed CSS property.
    pub fn with_after_style(mut self, prop: &str, val: &str) -> Self {
        self.after_styles
            .insert(prop.to_ascii_lowercase(), val.to_string());
        self
    }

    /// Builder helper to append a child node.
    pub fn with_child(mut self, child: DomNode) -> Self {
        self.children.push(child);
        self
    }

    /// Recursively aggregates text content across this node and all descendants.
    pub fn aggregated_text(&self) -> String {
        let mut out = self.text.clone();
        for child in &self.children {
            let ct = child.aggregated_text();
            if !ct.is_empty() {
                if !out.is_empty() && !out.ends_with(' ') && !ct.starts_with(' ') {
                    out.push(' ');
                }
                out.push_str(&ct);
            }
        }
        out
    }
}

struct FlatDomIndex<'a> {
    nodes: Vec<&'a DomNode>,
    id_to_idx: HashMap<usize, usize>,
    parents: Vec<Option<usize>>,
    siblings: Vec<(Option<usize>, usize)>,
    children_map: Vec<Vec<usize>>,
}

impl<'a> FlatDomIndex<'a> {
    fn build(root: &'a DomNode) -> Self {
        let mut idx = Self {
            nodes: Vec::new(),
            id_to_idx: HashMap::new(),
            parents: Vec::new(),
            siblings: Vec::new(),
            children_map: Vec::new(),
        };
        idx.visit(root, None, None, 0);
        idx
    }

    fn visit(
        &mut self,
        node: &'a DomNode,
        parent: Option<usize>,
        prev_sibling: Option<usize>,
        child_pos: usize,
    ) -> usize {
        let my_idx = self.nodes.len();
        self.nodes.push(node);
        self.id_to_idx.insert(node.id, my_idx);
        self.parents.push(parent);
        self.siblings.push((prev_sibling, child_pos));
        self.children_map.push(Vec::new());
        if let Some(p) = parent {
            self.children_map[p].push(my_idx);
        }

        let mut prev: Option<usize> = None;
        for (pos, child) in node.children.iter().enumerate() {
            let child_idx = self.visit(child, Some(my_idx), prev, pos);
            prev = Some(child_idx);
        }
        my_idx
    }

    fn collect_descendants(&self, idx: usize, out: &mut Vec<usize>) {
        for &c in &self.children_map[idx] {
            out.push(c);
            self.collect_descendants(c, out);
        }
    }
}

/// Evaluates `ProceduralSelector` expressions against a `DomNode` tree.
#[derive(Debug, Clone, Default)]
pub struct ProceduralEvaluator {
    pub current_url_path: String,
}

impl ProceduralEvaluator {
    /// Creates an evaluator configured for `current_url_path` (for `:matches-path()`).
    pub fn new(current_url_path: &str) -> Self {
        Self {
            current_url_path: current_url_path.to_string(),
        }
    }

    /// Evaluates `selector` against `root`, returning matching `DomNode::id`s in document order.
    pub fn evaluate(&self, root: &DomNode, selector: &ProceduralSelector) -> Vec<usize> {
        let flat = FlatDomIndex::build(root);
        let mut current: Vec<usize> = (0..flat.nodes.len()).collect();

        for step in &selector.steps {
            current = self.apply_step(&flat, &current, step);
            if current.is_empty() {
                break;
            }
        }

        current.sort_unstable();
        current.dedup();
        current.into_iter().map(|i| flat.nodes[i].id).collect()
    }

    fn apply_step(
        &self,
        flat: &FlatDomIndex<'_>,
        candidates: &[usize],
        step: &ProceduralStep,
    ) -> Vec<usize> {
        match step {
            ProceduralStep::CssBase(css_sel) => candidates
                .iter()
                .copied()
                .filter(|&idx| matches_css_selector_chain(flat, idx, css_sel))
                .collect(),
            ProceduralStep::Has(sub_selectors) => candidates
                .iter()
                .copied()
                .filter(|&idx| {
                    let mut desc = Vec::new();
                    flat.collect_descendants(idx, &mut desc);
                    sub_selectors.iter().any(|sub| {
                        let matched_desc = self.eval_scoped(flat, &desc, sub);
                        !matched_desc.is_empty()
                    })
                })
                .collect(),
            ProceduralStep::Not(sub_selectors) => candidates
                .iter()
                .copied()
                .filter(|&idx| {
                    !sub_selectors
                        .iter()
                        .any(|sub| !self.eval_scoped(flat, &[idx], sub).is_empty())
                })
                .collect(),
            ProceduralStep::MatchesAny(sub_selectors) => candidates
                .iter()
                .copied()
                .filter(|&idx| {
                    sub_selectors
                        .iter()
                        .any(|sub| !self.eval_scoped(flat, &[idx], sub).is_empty())
                })
                .collect(),
            ProceduralStep::HasText(pat) => candidates
                .iter()
                .copied()
                .filter(|&idx| pat.matches(&flat.nodes[idx].aggregated_text()))
                .collect(),
            ProceduralStep::MatchesCss {
                target,
                property,
                pattern,
            } => candidates
                .iter()
                .copied()
                .filter(|&idx| {
                    let map = match target {
                        CssMatchTarget::Element => &flat.nodes[idx].computed_styles,
                        CssMatchTarget::Before => &flat.nodes[idx].before_styles,
                        CssMatchTarget::After => &flat.nodes[idx].after_styles,
                    };
                    map.get(property)
                        .is_some_and(|val| pattern.matches(val))
                })
                .collect(),
            ProceduralStep::MatchesAttr {
                name_pattern,
                value_pattern,
            } => candidates
                .iter()
                .copied()
                .filter(|&idx| {
                    flat.nodes[idx].attributes.iter().any(|(k, v)| {
                        name_pattern.matches(k)
                            && value_pattern
                                .as_ref()
                                .is_none_or(|vp| vp.matches(v))
                    })
                })
                .collect(),
            ProceduralStep::MatchesPath(pat) => {
                if pat.matches(&self.current_url_path) {
                    candidates.to_vec()
                } else {
                    Vec::new()
                }
            }
            ProceduralStep::MinTextLength(min_len) => candidates
                .iter()
                .copied()
                .filter(|&idx| flat.nodes[idx].aggregated_text().chars().count() >= *min_len)
                .collect(),
            ProceduralStep::UpwardSteps(levels) => {
                let mut out = Vec::new();
                for &idx in candidates {
                    let mut cur = Some(idx);
                    for _ in 0..*levels {
                        cur = cur.and_then(|c| flat.parents[c]);
                    }
                    if let Some(anc) = cur {
                        out.push(anc);
                    }
                }
                out
            }
            ProceduralStep::UpwardSelector(target_sel) => {
                let mut out = Vec::new();
                for &idx in candidates {
                    let mut cur = flat.parents[idx];
                    while let Some(anc) = cur {
                        if !self.eval_scoped(flat, &[anc], target_sel).is_empty() {
                            out.push(anc);
                            break;
                        }
                        cur = flat.parents[anc];
                    }
                }
                out
            }
            ProceduralStep::XPath(expr) => candidates
                .iter()
                .copied()
                .filter(|&idx| eval_simple_xpath(flat.nodes[idx], expr))
                .collect(),
        }
    }

    fn eval_scoped(
        &self,
        flat: &FlatDomIndex<'_>,
        initial: &[usize],
        selector: &ProceduralSelector,
    ) -> Vec<usize> {
        let mut current = initial.to_vec();
        for step in &selector.steps {
            current = self.apply_step(flat, &current, step);
            if current.is_empty() {
                break;
            }
        }
        current
    }
}

fn eval_simple_xpath(node: &DomNode, expr: &str) -> bool {
    let trimmed = expr.trim().trim_start_matches(".//").trim_start_matches("//");
    if let Some((tag_part, pred)) = trimmed.split_once('[') {
        let tag_ok = tag_part.is_empty()
            || tag_part == "*"
            || node.tag.eq_ignore_ascii_case(tag_part.trim());
        if !tag_ok {
            return false;
        }
        let pred_body = pred.trim_end_matches(']').trim();
        if let Some(rest) = pred_body.strip_prefix("contains(text(),")
            && let Some(inner) = rest.strip_suffix(')')
        {
            let needle = strip_matching_quotes(inner.trim());
            return node.aggregated_text().contains(needle);
        }
        if let Some((attr, val)) = pred_body.split_once('=') {
            let attr_name = attr.trim().trim_start_matches('@');
            let expected = strip_matching_quotes(val.trim());
            return node
                .attributes
                .get(attr_name)
                .is_some_and(|v| v == expected);
        }
        return true;
    }
    trimmed == "*" || node.tag.eq_ignore_ascii_case(trimmed)
}

fn matches_css_selector_chain(flat: &FlatDomIndex<'_>, node_idx: usize, selector: &str) -> bool {
    for part in split_top_level_commas(selector) {
        if matches_complex_css_selector(flat, node_idx, part.trim()) {
            return true;
        }
    }
    false
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut b_depth = 0usize;
    let mut p_depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            i = skip_quoted(s, i);
            continue;
        }
        match bytes[i] {
            b'[' => b_depth += 1,
            b']' => b_depth = b_depth.saturating_sub(1),
            b'(' => p_depth += 1,
            b')' => p_depth = p_depth.saturating_sub(1),
            b',' if b_depth == 0 && p_depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CssCombinator {
    Descendant,
    Child,
    AdjacentSibling,
    GeneralSibling,
}

fn tokenize_css_chain(selector: &str) -> Vec<(Option<CssCombinator>, String)> {
    let mut tokens = Vec::new();
    let bytes = selector.as_bytes();
    let mut i = 0usize;
    let mut pending_comb: Option<CssCombinator> = None;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            if !tokens.is_empty() && pending_comb.is_none() {
                pending_comb = Some(CssCombinator::Descendant);
            }
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        match bytes[i] {
            b'>' => {
                pending_comb = Some(CssCombinator::Child);
                i += 1;
                continue;
            }
            b'+' => {
                pending_comb = Some(CssCombinator::AdjacentSibling);
                i += 1;
                continue;
            }
            b'~' => {
                pending_comb = Some(CssCombinator::GeneralSibling);
                i += 1;
                continue;
            }
            _ => {}
        }
        let start = i;
        let mut b_depth = 0usize;
        let mut p_depth = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'"' || bytes[i] == b'\'' {
                i = skip_quoted(selector, i);
                continue;
            }
            if bytes[i] == b'[' {
                b_depth += 1;
            } else if bytes[i] == b']' {
                b_depth = b_depth.saturating_sub(1);
            } else if bytes[i] == b'(' {
                p_depth += 1;
            } else if bytes[i] == b')' {
                p_depth = p_depth.saturating_sub(1);
            } else if b_depth == 0
                && p_depth == 0
                && (bytes[i].is_ascii_whitespace()
                    || bytes[i] == b'>'
                    || bytes[i] == b'+'
                    || bytes[i] == b'~')
            {
                break;
            }
            i += 1;
        }
        let compound = selector[start..i].trim();
        if !compound.is_empty() {
            tokens.push((pending_comb.take(), compound.to_string()));
        }
    }
    tokens
}

fn matches_complex_css_selector(flat: &FlatDomIndex<'_>, node_idx: usize, selector: &str) -> bool {
    let chain = tokenize_css_chain(selector);
    if chain.is_empty() {
        return false;
    }
    matches_chain_rev(flat, node_idx, &chain, chain.len() - 1)
}

fn matches_chain_rev(
    flat: &FlatDomIndex<'_>,
    node_idx: usize,
    chain: &[(Option<CssCombinator>, String)],
    pos: usize,
) -> bool {
    if !matches_compound_selector(flat.nodes[node_idx], &chain[pos].1) {
        return false;
    }
    if pos == 0 {
        return true;
    }
    let Some(comb) = chain[pos].0 else {
        return true;
    };
    match comb {
        CssCombinator::Child => flat.parents[node_idx]
            .is_some_and(|p| matches_chain_rev(flat, p, chain, pos - 1)),
        CssCombinator::Descendant => {
            let mut cur = flat.parents[node_idx];
            while let Some(p) = cur {
                if matches_chain_rev(flat, p, chain, pos - 1) {
                    return true;
                }
                cur = flat.parents[p];
            }
            false
        }
        CssCombinator::AdjacentSibling => flat.siblings[node_idx]
            .0
            .is_some_and(|prev| matches_chain_rev(flat, prev, chain, pos - 1)),
        CssCombinator::GeneralSibling => {
            let mut cur = flat.siblings[node_idx].0;
            while let Some(prev) = cur {
                if matches_chain_rev(flat, prev, chain, pos - 1) {
                    return true;
                }
                cur = flat.siblings[prev].0;
            }
            false
        }
    }
}

fn matches_compound_selector(node: &DomNode, compound: &str) -> bool {
    let bytes = compound.as_bytes();
    let mut i = 0usize;

    // Optional leading tag name or `*`
    let tag_start = i;
    while i < bytes.len()
        && bytes[i] != b'.'
        && bytes[i] != b'#'
        && bytes[i] != b'['
        && bytes[i] != b':'
    {
        i += 1;
    }
    if i > tag_start {
        let tag = &compound[tag_start..i];
        if tag != "*" && !node.tag.eq_ignore_ascii_case(tag) {
            return false;
        }
    }

    while i < bytes.len() {
        match bytes[i] {
            b'#' => {
                i += 1;
                let s = i;
                while i < bytes.len()
                    && bytes[i] != b'.'
                    && bytes[i] != b'#'
                    && bytes[i] != b'['
                    && bytes[i] != b':'
                {
                    i += 1;
                }
                let expected_id = &compound[s..i];
                if node.elem_id.as_deref() != Some(expected_id) {
                    return false;
                }
            }
            b'.' => {
                i += 1;
                let s = i;
                while i < bytes.len()
                    && bytes[i] != b'.'
                    && bytes[i] != b'#'
                    && bytes[i] != b'['
                    && bytes[i] != b':'
                {
                    i += 1;
                }
                let expected_cls = &compound[s..i];
                if !node.classes.iter().any(|c| c == expected_cls) {
                    return false;
                }
            }
            b'[' => {
                let end = skip_balanced(compound, i, b'[', b']');
                let attr_expr = &compound[i + 1..end.saturating_sub(1)];
                if !matches_attr_selector(node, attr_expr) {
                    return false;
                }
                i = end;
            }
            b':' => {
                i += 1;
                let s = i;
                while i < bytes.len() && bytes[i] != b':' && bytes[i] != b'[' {
                    if bytes[i] == b'(' {
                        i = skip_balanced(compound, i, b'(', b')');
                        break;
                    }
                    i += 1;
                }
                let pseudo = &compound[s..i];
                if pseudo == "empty" && (!node.children.is_empty() || !node.text.is_empty()) {
                    return false;
                }
            }
            _ => i += 1,
        }
    }
    true
}

fn matches_attr_selector(node: &DomNode, expr: &str) -> bool {
    let trimmed = expr.trim();
    for (op, kind) in [("*=", 1), ("^=", 2), ("$=", 3), ("~=", 4), ("=", 0)] {
        if let Some((attr_raw, val_raw)) = trimmed.split_once(op) {
            let attr = attr_raw.trim();
            let val = strip_matching_quotes(val_raw.trim());
            let Some(actual) = node.attributes.get(attr) else {
                return false;
            };
            return match kind {
                0 => actual == val,
                1 => actual.contains(val),
                2 => actual.starts_with(val),
                3 => actual.ends_with(val),
                4 => actual.split_whitespace().any(|w| w == val),
                _ => false,
            };
        }
    }
    node.attributes.contains_key(trimmed)
}

/// Indexed cosmetic & procedural rule collection for a domain.
#[derive(Debug, Clone, Default)]
pub struct CosmeticFilterEngine {
    ps: PublicSuffixMatcher,
    generic_hiding: Vec<String>,
    generic_exceptions: HashSet<String>,
    domain_rules: ShieldHostTrie<CosmeticRule>,
    generic_procedural: Vec<ProceduralSelector>,
    generic_scriptlets: Vec<(String, Vec<String>)>,
}

/// Cosmetic & procedural payload compiled for a page origin.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PageCosmeticBundle {
    pub hiding_selectors: Vec<String>,
    pub injected_styles: Vec<String>,
    pub procedural_selectors: Vec<ProceduralSelector>,
    pub scriptlets: Vec<(String, Vec<String>)>,
}

impl CosmeticFilterEngine {
    /// Creates an empty `CosmeticFilterEngine`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses and indexes a single cosmetic line.
    pub fn add_rule_line(&mut self, line: &str) -> Result<bool, RegexCompileError> {
        let Some(rule) = CosmeticRule::parse(line)? else {
            return Ok(false);
        };
        if rule.is_generic() && rule.domains.exclude.is_empty() {
            match &rule.kind {
                CosmeticRuleKind::Hide => self.generic_hiding.push(rule.selector_raw),
                CosmeticRuleKind::Exception => {
                    self.generic_exceptions.insert(rule.selector_raw);
                }
                CosmeticRuleKind::Procedural(ps)
                | CosmeticRuleKind::RemoveElement(ps) => {
                    self.generic_procedural.push(ps.clone());
                }
                CosmeticRuleKind::Scriptlet { name, args } => {
                    self.generic_scriptlets.push((name.clone(), args.clone()));
                }
                _ => self.domain_rules.insert("*", rule),
            }
            return Ok(true);
        }

        if rule.domains.include.is_empty() {
            self.domain_rules.insert("*", rule);
        } else {
            let includes = rule.domains.include.clone();
            for inc in includes {
                self.domain_rules.insert(&inc, rule.clone());
            }
        }
        Ok(true)
    }

    /// Resolves cosmetic selectors, injected styles, procedural filters, and scriptlets
    /// applicable to `host`, honoring document flags (`generichide`, `specifichide`, `elemhide`).
    pub fn resolve_for_host(
        &self,
        host: &str,
        doc_flags: DocumentExceptionFlags,
    ) -> PageCosmeticBundle {
        let mut bundle = PageCosmeticBundle::default();
        if doc_flags.document || doc_flags.elemhide {
            return bundle;
        }

        let norm = normalize_hostname(host);
        let mut suppressed_selectors: HashSet<String> = self.generic_exceptions.clone();
        let mut suppressed_procedural: HashSet<String> = HashSet::new();
        let mut suppressed_scriptlets: HashSet<(String, Vec<String>)> = HashSet::new();

        let mut matched_rules: Vec<&CosmeticRule> = Vec::new();
        matched_rules.extend(self.domain_rules.collect_ancestors("*"));
        matched_rules.extend(self.domain_rules.collect_ancestors(&norm));

        for rule in &matched_rules {
            if !rule.domains.matches_host(&norm, &self.ps) {
                continue;
            }
            match &rule.kind {
                CosmeticRuleKind::Exception => {
                    suppressed_selectors.insert(rule.selector_raw.clone());
                }
                CosmeticRuleKind::ProceduralException(ps) => {
                    suppressed_procedural.insert(ps.raw.clone());
                }
                CosmeticRuleKind::ScriptletException { name, args } => {
                    suppressed_scriptlets.insert((name.clone(), args.clone()));
                }
                _ => {}
            }
        }

        if !doc_flags.generichide {
            for sel in &self.generic_hiding {
                if !suppressed_selectors.contains(sel) {
                    bundle.hiding_selectors.push(sel.clone());
                }
            }
            for ps in &self.generic_procedural {
                if !suppressed_procedural.contains(&ps.raw) {
                    bundle.procedural_selectors.push(ps.clone());
                }
            }
            for sc in &self.generic_scriptlets {
                if !suppressed_scriptlets.contains(sc) {
                    bundle.scriptlets.push(sc.clone());
                }
            }
        }

        for rule in matched_rules {
            if !rule.domains.matches_host(&norm, &self.ps) {
                continue;
            }
            let is_gen = rule.is_generic();
            if is_gen && doc_flags.generichide {
                continue;
            }
            if !is_gen && doc_flags.specifichide {
                continue;
            }
            match &rule.kind {
                CosmeticRuleKind::Hide => {
                    if !suppressed_selectors.contains(&rule.selector_raw) {
                        bundle.hiding_selectors.push(rule.selector_raw.clone());
                    }
                }
                CosmeticRuleKind::StyleInject { css_body } => {
                    bundle.injected_styles.push(css_body.clone());
                }
                CosmeticRuleKind::Procedural(ps)
                | CosmeticRuleKind::RemoveElement(ps) => {
                    if !suppressed_procedural.contains(&ps.raw) {
                        bundle.procedural_selectors.push(ps.clone());
                    }
                }
                CosmeticRuleKind::RemoveAttr {
                    selector,
                    attr_name: _,
                }
                | CosmeticRuleKind::RemoveClass {
                    selector,
                    class_name: _,
                } => {
                    if !suppressed_procedural.contains(&selector.raw) {
                        bundle.procedural_selectors.push(selector.clone());
                    }
                }
                CosmeticRuleKind::Scriptlet { name, args } => {
                    let key = (name.clone(), args.clone());
                    if !suppressed_scriptlets.contains(&key) {
                        bundle.scriptlets.push(key);
                    }
                }
                CosmeticRuleKind::Exception
                | CosmeticRuleKind::ProceduralException(_)
                | CosmeticRuleKind::ScriptletException { .. } => {}
            }
        }

        bundle
    }
}

// ============================================================================
// 7. $removeparam Query-Tracker Stripper & $redirect= Surrogate Registry
// ============================================================================

/// Result of stripping tracking query parameters from a URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripUrlOutcome {
    pub cleaned_url: String,
    pub stripped_params: Vec<String>,
    pub was_modified: bool,
}

/// Built-in default tracking parameter database + `$removeparam=` rule executor.
///
/// Preserves exact parameter order, raw percent-encoding, valueless query flags,
/// and `#fragment` payloads.
#[derive(Debug, Clone)]
pub struct UrlTrackerStripper {
    global_params: HashSet<&'static str>,
    domain_scoped_params: HashMap<&'static str, Vec<&'static str>>,
    custom_global_params: HashSet<String>,
    exempt_domains: HashSet<String>,
    ps: PublicSuffixMatcher,
}

impl Default for UrlTrackerStripper {
    fn default() -> Self {
        Self::new()
    }
}

impl UrlTrackerStripper {
    /// Initializes `UrlTrackerStripper` with 95+ built-in global and domain-scoped
    /// tracking query parameters modeled on Brave Query Filter / AdGuard URL Tracking / uBO.
    pub fn new() -> Self {
        const GLOBAL_TRACKERS: &[&str] = &[
            // UTM / Google Analytics
            "utm_source",
            "utm_medium",
            "utm_campaign",
            "utm_term",
            "utm_content",
            "utm_id",
            "utm_source_platform",
            "utm_creative_format",
            "utm_marketing_tactic",
            "utm_cid",
            "utm_reader",
            "utm_name",
            "utm_pubreferrer",
            "utm_swu",
            "utm_viz_id",
            // Google Ads / Click IDs
            "gclid",
            "gclsrc",
            "dclid",
            "gbraid",
            "wbraid",
            "gad_source",
            "gad_campaignid",
            "srsltid",
            // Meta / Facebook / Instagram
            "fbclid",
            "fb_action_ids",
            "fb_action_types",
            "fb_ref",
            "fb_source",
            "fb_comment_id",
            "igshid",
            "igsh",
            // Microsoft / Bing / Clarity
            "msclkid",
            // Twitter / X
            "twclid",
            // TikTok
            "ttclid",
            // LinkedIn
            "li_fat_id",
            // Mailchimp
            "mc_cid",
            "mc_eid",
            // Yandex
            "yclid",
            "ymclid",
            "_openstat",
            // HubSpot
            "_hsenc",
            "_hsmi",
            "hsCtaTracking",
            "__hsfp",
            "__hssc",
            "__hstc",
            "hsa_acc",
            "hsa_cam",
            "hsa_grp",
            "hsa_ad",
            "hsa_src",
            "hsa_net",
            "hsa_ver",
            "hsa_kw",
            "hsa_mt",
            "hsa_tgt",
            "hsa_la",
            "hsa_ol",
            // Marketo / Eloqua / Pardot / Braze / Klaviyo / Drip / Vero / Omeda
            "mkt_tok",
            "elqTrackId",
            "elqTrack",
            "_ke",
            "ml_subscriber",
            "ml_subscriber_hash",
            "drip_email",
            "ck_subscriber_id",
            "vero_conv",
            "vero_id",
            "oly_anon_id",
            "oly_enc_id",
            "vgo_ee",
            "wickedid",
            "rb_clickid",
            "s_cid",
            // Matomo / Piwik / AT Internet
            "mtm_source",
            "mtm_medium",
            "mtm_campaign",
            "mtm_keyword",
            "mtm_content",
            "mtm_cid",
            "mtm_group",
            "mtm_placement",
            "pk_source",
            "pk_medium",
            "pk_campaign",
            "pk_kwd",
            "pk_content",
            "pk_cid",
            "at_medium",
            "at_campaign",
            "at_custom1",
            "at_custom2",
            "at_custom3",
            "at_custom4",
            // Pinterest / Reddit / Snapchat / Impact / Yahoo / Adobe / Other
            "epik",
            "rdt_cid",
            "sclid",
            "irclickid",
            "guce_referrer",
            "guce_referrer_sig",
            "sc_cid",
            "ncid",
            "cmpid",
            "icid",
            "zanpid",
            "_bta_tid",
            "_bta_c",
            "trk_contact",
            "trk_msg",
            "trk_module",
            "trk_sid",
            "gdfms",
            "gdftrk",
            "gdffi",
            "oft_id",
            "oft_k",
            "oft_lk",
            "oft_d",
            "oft_c",
            "oft_ck",
            "oft_ids",
            "oft_sk",
            "pi_list_email",
        ];

        let mut global_params = HashSet::with_capacity(GLOBAL_TRACKERS.len() * 2);
        for &p in GLOBAL_TRACKERS {
            global_params.insert(p);
        }

        let mut domain_scoped_params: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
        domain_scoped_params.insert("youtube.com", vec!["si", "pp"]);
        domain_scoped_params.insert("youtu.be", vec!["si"]);
        domain_scoped_params.insert("open.spotify.com", vec!["si"]);
        domain_scoped_params.insert("twitter.com", vec!["s", "t", "ref_src", "ref_url"]);
        domain_scoped_params.insert("x.com", vec!["s", "t", "ref_src", "ref_url"]);
        domain_scoped_params.insert("reddit.com", vec!["share_id", "rdt"]);
        domain_scoped_params.insert("amazon.com", vec!["pd_rd_r", "pd_rd_w", "pd_rd_wg", "pf_rd_p", "pf_rd_r", "ref_"]);
        domain_scoped_params.insert("bilibili.com", vec!["spm_id_from", "vd_source", "from_spmid"]);
        domain_scoped_params.insert("aliexpress.com", vec!["spm", "scm", "aff_fcid", "aff_fsk", "aff_platform", "aff_trace_key"]);

        Self {
            global_params,
            domain_scoped_params,
            custom_global_params: HashSet::new(),
            exempt_domains: HashSet::new(),
            ps: PublicSuffixMatcher::new(),
        }
    }

    /// Returns the number of built-in global tracking query parameters.
    pub fn builtin_param_count(&self) -> usize {
        self.global_params.len()
    }

    /// Registers an additional global tracking parameter name.
    pub fn add_custom_param(&mut self, name: &str) {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            self.custom_global_params.insert(trimmed.to_string());
        }
    }

    /// Exempts a domain (and its subdomains) from automatic built-in stripping.
    pub fn exempt_domain(&mut self, domain: &str) {
        let norm = normalize_hostname(domain);
        if !norm.is_empty() {
            self.exempt_domains.insert(norm);
        }
    }

    /// Strips built-in tracking query parameters while preserving order and encoding.
    pub fn strip_url(&self, raw_url: &str) -> StripUrlOutcome {
        self.strip_url_with_specs(raw_url, &[], true)
    }

    /// Strips tracking parameters using both `ShieldFilterEngine` `$removeparam=` rules
    /// (respecting `@@` exceptions) and built-in tracker parameter rules.
    pub fn strip_url_with_engine(
        &self,
        raw_url: &str,
        source_host: &str,
        resource_type: ResourceTypeMask,
        engine: &ShieldFilterEngine,
    ) -> StripUrlOutcome {
        let parsed = ParsedUrlView::parse(raw_url);
        let ctx = RequestContext::build(&parsed, source_host, resource_type, &self.ps);
        let specs = engine.matching_removeparam_specs(&ctx);
        self.strip_url_with_specs(raw_url, &specs, true)
    }

    /// Strips query parameters matching either `extra_specs` or (when `apply_builtins` is true)
    /// the built-in tracking parameter lists.
    pub fn strip_url_with_specs(
        &self,
        raw_url: &str,
        extra_specs: &[RemoveParamSpec],
        apply_builtins: bool,
    ) -> StripUrlOutcome {
        let parsed = ParsedUrlView::parse(raw_url);
        let Some(ref query) = parsed.query else {
            return StripUrlOutcome {
                cleaned_url: raw_url.to_string(),
                stripped_params: Vec::new(),
                was_modified: false,
            };
        };

        let host_exempt = self
            .exempt_domains
            .iter()
            .any(|d| host_is_sub_or_equal(&parsed.host, d));
        let reg_domain = self.ps.registrable_domain(&parsed.host);
        let scoped_list = self
            .domain_scoped_params
            .get(reg_domain.as_str())
            .or_else(|| self.domain_scoped_params.get(parsed.host.as_str()));

        let mut kept_pairs: Vec<&str> = Vec::new();
        let mut stripped_params: Vec<String> = Vec::new();

        for raw_pair in query.split('&') {
            if raw_pair.is_empty() {
                continue;
            }
            let raw_key = raw_pair.split_once('=').map(|(k, _)| k).unwrap_or(raw_pair);
            let decoded_key = percent_decode_lossy(raw_key);

            let mut should_remove = false;
            if apply_builtins && !host_exempt {
                if self.global_params.contains(decoded_key.as_str())
                    || self.custom_global_params.contains(decoded_key.as_str())
                {
                    should_remove = true;
                } else if let Some(scoped) = scoped_list
                    && scoped.contains(&decoded_key.as_str())
                {
                    should_remove = true;
                }
            }

            if !should_remove {
                for spec in extra_specs {
                    if spec.should_strip(&decoded_key, raw_pair) {
                        should_remove = true;
                        break;
                    }
                }
            }

            if should_remove {
                stripped_params.push(decoded_key);
            } else {
                kept_pairs.push(raw_pair);
            }
        }

        if stripped_params.is_empty() {
            return StripUrlOutcome {
                cleaned_url: raw_url.to_string(),
                stripped_params,
                was_modified: false,
            };
        }

        let new_query = if kept_pairs.is_empty() {
            None
        } else {
            Some(kept_pairs.join("&"))
        };
        let cleaned_url = parsed.rebuild_with_query(new_query.as_deref());
        StripUrlOutcome {
            cleaned_url,
            stripped_params,
            was_modified: true,
        }
    }
}

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Content payload and MIME metadata for a `$redirect=` surrogate resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurrogateResource {
    pub canonical_name: String,
    pub mime_type: String,
    pub body: Vec<u8>,
    pub is_binary: bool,
}

impl SurrogateResource {
    /// Returns the body as UTF-8 text when `is_binary` is false.
    pub fn as_text(&self) -> Option<&str> {
        if self.is_binary {
            None
        } else {
            std::str::from_utf8(&self.body).ok()
        }
    }

    /// Encodes the surrogate as an RFC 2397 `data:` URI (base64 encoded).
    pub fn to_data_uri(&self) -> String {
        let b64 = encode_base64(&self.body);
        format!("data:{};base64,{}", self.mime_type, b64)
    }
}

/// Registry of built-in and custom `$redirect=` surrogate resources (uBO + AdGuard aliases).
#[derive(Debug, Clone)]
pub struct SurrogateRegistry {
    resources: HashMap<String, SurrogateResource>,
    aliases: HashMap<String, String>,
}

impl Default for SurrogateRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SurrogateRegistry {
    /// Constructs a `SurrogateRegistry` preloaded with standard uBlock Origin / Brave surrogates.
    pub fn new() -> Self {
        let mut reg = Self {
            resources: HashMap::new(),
            aliases: HashMap::new(),
        };
        reg.register_defaults();
        reg
    }

    /// Registers a surrogate resource along with optional alias names.
    pub fn register(&mut self, resource: SurrogateResource, aliases: &[&str]) {
        let key = normalize_surrogate_key(&resource.canonical_name);
        self.aliases.insert(key.clone(), key.clone());
        for &alias in aliases {
            self.aliases
                .insert(normalize_surrogate_key(alias), key.clone());
        }
        self.resources.insert(key, resource);
    }

    /// Resolves a `$redirect=` target name (handling `:priority` suffixes and uBO/AdGuard aliases).
    pub fn resolve(&self, name_or_alias: &str) -> Option<&SurrogateResource> {
        let stripped_prio = strip_redirect_priority(name_or_alias);
        let norm = normalize_surrogate_key(stripped_prio);
        let canonical = self.aliases.get(&norm)?;
        self.resources.get(canonical)
    }

    /// Returns the total number of distinct registered surrogate resources.
    pub fn resource_count(&self) -> usize {
        self.resources.len()
    }

    /// Lists all canonical surrogate names in sorted order.
    pub fn list_canonical_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .resources
            .values()
            .map(|r| r.canonical_name.clone())
            .collect();
        names.sort_unstable();
        names
    }

    fn register_defaults(&mut self) {
        // 1. noop.js
        self.register(
            SurrogateResource {
                canonical_name: "noop.js".to_string(),
                mime_type: "application/javascript".to_string(),
                body: b"(function(){'use strict';})();".to_vec(),
                is_binary: false,
            },
            &["noopjs", "empty", "noop-0.1s.mp3", "noop-js"],
        );

        // 2. noop.txt
        self.register(
            SurrogateResource {
                canonical_name: "noop.txt".to_string(),
                mime_type: "text/plain".to_string(),
                body: Vec::new(),
                is_binary: false,
            },
            &["nooptext"],
        );

        // 3. noop.html
        self.register(
            SurrogateResource {
                canonical_name: "noop.html".to_string(),
                mime_type: "text/html".to_string(),
                body: b"<!DOCTYPE html><html><head><title></title></head><body></body></html>"
                    .to_vec(),
                is_binary: false,
            },
            &["noopframe", "empty.html"],
        );

        // 4. empty.css / noop.css
        self.register(
            SurrogateResource {
                canonical_name: "empty.css".to_string(),
                mime_type: "text/css".to_string(),
                body: b"/* nirvana-surrogate-empty-css */\n".to_vec(),
                is_binary: false,
            },
            &["noop.css", "noopcss", "empty-css"],
        );

        // 5. 1x1.gif (valid 43-byte transparent GIF89a)
        const GIF_1X1: &[u8] = &[
            0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0xff,
            0xff, 0xff, 0x00, 0x00, 0x00, 0x21, 0xf9, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00, 0x2c,
            0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x44, 0x01, 0x00,
            0x3b,
        ];
        self.register(
            SurrogateResource {
                canonical_name: "1x1.gif".to_string(),
                mime_type: "image/gif".to_string(),
                body: GIF_1X1.to_vec(),
                is_binary: true,
            },
            &["1x1-transparent.gif", "pixel.gif", "noop.gif"],
        );

        // 6. 2x2.png (synthesized valid RGBA transparent PNG with authentic CRC32 & Adler32)
        self.register(
            SurrogateResource {
                canonical_name: "2x2.png".to_string(),
                mime_type: "image/png".to_string(),
                body: build_transparent_rgba_png(2, 2),
                is_binary: true,
            },
            &["2x2-transparent.png", "noop.png"],
        );

        // 7. 32x32.png
        self.register(
            SurrogateResource {
                canonical_name: "32x32.png".to_string(),
                mime_type: "image/png".to_string(),
                body: build_transparent_rgba_png(32, 32),
                is_binary: true,
            },
            &["32x32-transparent.png"],
        );

        // 8. google-analytics_analytics.js
        self.register(
            SurrogateResource {
                canonical_name: "google-analytics_analytics.js".to_string(),
                mime_type: "application/javascript".to_string(),
                body: br#"(function(){'use strict';
const noopfn=function(){};
const Tracker=function(){};
Tracker.prototype.get=noopfn;
Tracker.prototype.set=noopfn;
Tracker.prototype.send=noopfn;
const gaName=window.GoogleAnalyticsObject||'ga';
const ga=function(){
  const args=Array.from(arguments);
  for(const a of args){
    if(a&&typeof a==='object'&&typeof a.hitCallback==='function'){
      try{setTimeout(a.hitCallback,1);}catch(_){}
    }
  }
  if(typeof ga.q==='undefined'){ga.q=[];}
};
ga.l=Date.now();
ga.create=function(){return new Tracker();};
ga.getByName=function(){return new Tracker();};
ga.getAll=function(){return [new Tracker()];};
ga.remove=noopfn;
ga.loaded=true;
const queued=window[gaName]&&window[gaName].q;
window[gaName]=ga;
if(Array.isArray(queued)){for(const args of queued){try{ga.apply(null,args);}catch(_){}}}
const dl=window.dataLayer;
if(Array.isArray(dl)&&typeof dl.push==='function'&&!dl._nirvanaPatched){
  dl._nirvanaPatched=true;
  const origPush=dl.push.bind(dl);
  dl.push=function(obj){
    if(obj&&typeof obj.eventCallback==='function'){
      try{setTimeout(obj.eventCallback,1);}catch(_){}
    }
    return origPush(obj);
  };
}
})();"#
                    .to_vec(),
                is_binary: false,
            },
            &["google-analytics.com/analytics.js", "analytics.js"],
        );

        // 9. google-analytics_ga.js
        self.register(
            SurrogateResource {
                canonical_name: "google-analytics_ga.js".to_string(),
                mime_type: "application/javascript".to_string(),
                body: br#"(function(){'use strict';
const noop=function(){};
const tracker={_trackPageview:noop,_trackEvent:noop,_setAccount:noop,_setDomainName:noop,_setCustomVar:noop,_getLinkerUrl:function(u){return u;}};
window._gat={_getTracker:function(){return tracker;},_createTracker:function(){return tracker;},_getTrackerByName:function(){return tracker;}};
const gaq=window._gaq||[];
gaq.push=function(cmd){if(typeof cmd==='function'){try{cmd();}catch(_){}}return 0;};
window._gaq=gaq;
})();"#
                    .to_vec(),
                is_binary: false,
            },
            &["google-analytics.com/ga.js", "ga.js"],
        );

        // 10. googletagmanager_gtm.js
        self.register(
            SurrogateResource {
                canonical_name: "googletagmanager_gtm.js".to_string(),
                mime_type: "application/javascript".to_string(),
                body: br#"(function(){'use strict';
const noop=function(){};
const dl=window.dataLayer=window.dataLayer||[];
const invokeCb=function(entry){
  if(entry&&typeof entry==='object'&&typeof entry.eventCallback==='function'){
    try{setTimeout(entry.eventCallback,1);}catch(_){}
  }
  if(entry&&typeof entry==='object'&&typeof entry.length==='number'&&entry.length>0){
    const last=entry[entry.length-1];
    if(last&&typeof last==='object'&&typeof last.event_callback==='function'){
      try{setTimeout(last.event_callback,1);}catch(_){}
    }
  }
};
for(const item of dl){invokeCb(item);}
const origPush=dl.push.bind(dl);
dl.push=function(){
  for(const arg of arguments){invokeCb(arg);}
  return origPush.apply(dl,arguments);
};
window.google_tag_manager=window.google_tag_manager||{};
window.gtag=window.gtag||function(){
  const last=arguments[arguments.length-1];
  if(last&&typeof last==='object'&&typeof last.event_callback==='function'){
    try{setTimeout(last.event_callback,1);}catch(_){}
  }
};
if(typeof window.ga==='undefined'){window.ga=noop;}
})();"#
                    .to_vec(),
                is_binary: false,
            },
            &["googletagmanager.com/gtm.js", "gtm.js", "gtag.js"],
        );

        // 11. googlesyndication_adsbygoogle.js
        self.register(
            SurrogateResource {
                canonical_name: "googlesyndication_adsbygoogle.js".to_string(),
                mime_type: "application/javascript".to_string(),
                body: br#"(function(){'use strict';
const abg=window.adsbygoogle||[];
abg.loaded=true;
abg.push=function(obj){
  if(obj&&typeof obj.callback==='function'){try{obj.callback();}catch(_){}}
  return 0;
};
window.adsbygoogle=abg;
})();"#
                    .to_vec(),
                is_binary: false,
            },
            &["googlesyndication.com/adsbygoogle.js", "adsbygoogle.js"],
        );

        // 12. google-ima.js
        self.register(
            SurrogateResource {
                canonical_name: "google-ima.js".to_string(),
                mime_type: "application/javascript".to_string(),
                body: br#"(function(){'use strict';
const noop=function(){};
const AdsManager=function(){};
AdsManager.prototype={addEventListener:noop,init:noop,start:noop,stop:noop,destroy:noop,resize:noop,pause:noop,resume:noop,setVolume:noop,getRemainingTime:function(){return 0;}};
const AdsLoader=function(){this._listeners={};};
AdsLoader.prototype={addEventListener:function(t,cb){this._listeners[t]=cb;},removeEventListener:noop,requestAds:function(){},contentComplete:noop,destroy:noop};
const AdDisplayContainer=function(){};
AdDisplayContainer.prototype={initialize:noop,destroy:noop};
window.google=window.google||{};
window.google.ima={AdDisplayContainer:AdDisplayContainer,AdsLoader:AdsLoader,AdsManager:AdsManager,AdsRequest:function(){},AdsRenderingSettings:function(){},ViewMode:{NORMAL:'normal',FULLSCREEN:'fullscreen'},AdEvent:{Type:{COMPLETE:'complete',ALL_ADS_COMPLETED:'allAdsCompleted'}},AdErrorEvent:{Type:{AD_ERROR:'adError'}},AdsManagerLoadedEvent:{Type:{ADS_MANAGER_LOADED:'adsManagerLoaded'}},settings:{setVpaidMode:noop,setLocale:noop}};
})();"#
                    .to_vec(),
                is_binary: false,
            },
            &["google-ima3.js", "ima3.js"],
        );

        // 13. facebook_fbevents.js
        self.register(
            SurrogateResource {
                canonical_name: "facebook_fbevents.js".to_string(),
                mime_type: "application/javascript".to_string(),
                body: br#"(function(){'use strict';
const noop=function(){};
const fbq=function(){if(fbq.callMethod){fbq.callMethod.apply(fbq,arguments);}else{fbq.queue.push(arguments);}};
fbq.push=fbq;fbq.loaded=true;fbq.version='2.0';fbq.queue=[];fbq.disablePushState=true;
window.fbq=window.fbq||fbq;
window._fbq=window._fbq||fbq;
window.FB={init:noop,AppEvents:{logPageView:noop,logEvent:noop}};
})();"#
                    .to_vec(),
                is_binary: false,
            },
            &["connect.facebook.net/en_US/fbevents.js", "fbevents.js"],
        );

        // 14. scorecardresearch_beacon.js
        self.register(
            SurrogateResource {
                canonical_name: "scorecardresearch_beacon.js".to_string(),
                mime_type: "application/javascript".to_string(),
                body: br#"(function(){'use strict';window.COMSCORE={purge:function(){},beacon:function(){}};})();"#
                    .to_vec(),
                is_binary: false,
            },
            &["scorecardresearch.com/beacon.js", "beacon.js", "comscore.js"],
        );

        // 15. amazon_apstag.js
        self.register(
            SurrogateResource {
                canonical_name: "amazon_apstag.js".to_string(),
                mime_type: "application/javascript".to_string(),
                body: br#"(function(){'use strict';
const noop=function(){};
window.apstag={init:noop,fetchBids:function(cfg,cb){if(typeof cb==='function'){setTimeout(function(){cb([]);},1);}},setDisplayBids:noop,targetingKeys:function(){return [];},rpa:noop};
})();"#
                    .to_vec(),
                is_binary: false,
            },
            &["amazon-adsystem.com/aax2/apstag.js", "apstag.js"],
        );

        // 16. outbrain_widget.js & doubleclick_instream_ad_status.js
        self.register(
            SurrogateResource {
                canonical_name: "outbrain_widget.js".to_string(),
                mime_type: "application/javascript".to_string(),
                body: br#"(function(){'use strict';window.OBR=window.OBR||{extern:{researchWidget:function(){},reloadWidget:function(){}}};})();"#
                    .to_vec(),
                is_binary: false,
            },
            &["widgets.outbrain.com/outbrain.js", "outbrain.js"],
        );

        self.register(
            SurrogateResource {
                canonical_name: "doubleclick_instream_ad_status.js".to_string(),
                mime_type: "application/javascript".to_string(),
                body: b"window.google_ad_status = 1;\n".to_vec(),
                is_binary: false,
            },
            &["doubleclick.net/instream/ad_status.js", "instream_ad_status.js"],
        );

        // 17. VAST / VMAP empty XML surrogates
        self.register(
            SurrogateResource {
                canonical_name: "noop_vast3.xml".to_string(),
                mime_type: "application/xml".to_string(),
                body: br#"<?xml version="1.0" encoding="UTF-8"?><VAST version="3.0"></VAST>"#
                    .to_vec(),
                is_binary: false,
            },
            &["noop-vast3.xml", "vast3.xml", "noop-vast2.xml", "noop_vast2.xml"],
        );

        self.register(
            SurrogateResource {
                canonical_name: "noop_vmap.xml".to_string(),
                mime_type: "application/xml".to_string(),
                body: br#"<?xml version="1.0" encoding="UTF-8"?><vmap:VMAP xmlns:vmap="http://www.iab.net/videosuite/vmap" version="1.0"></vmap:VMAP>"#
                    .to_vec(),
                is_binary: false,
            },
            &["noop-vmap.xml", "vmap-1.0.xml"],
        );

        // 18. Minimal MP3/MP4 binary stubs
        self.register(
            SurrogateResource {
                canonical_name: "noop.mp3".to_string(),
                mime_type: "audio/mpeg".to_string(),
                body: vec![0xff, 0xfb, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00],
                is_binary: true,
            },
            &["noop-0.5s.mp3", "noop-1s.mp3"],
        );
    }
}

fn strip_redirect_priority(raw: &str) -> &str {
    if let Some((name, prio)) = raw.rsplit_once(':')
        && prio.parse::<i32>().is_ok()
    {
        return name;
    }
    raw
}

/// Tracker scripts that pages call into, mapped to the stub that stands in for them.
/// Each entry is (host suffix, path rule, surrogate name); a path rule ending in `*`
/// matches by prefix, otherwise the path must end with it.
const SCRIPT_SURROGATES: &[(&str, &str, &str)] = &[
    ("google-analytics.com", "/analytics.js", "google-analytics_analytics.js"),
    ("google-analytics.com", "/ga.js", "google-analytics_ga.js"),
    ("googletagmanager.com", "/gtm.js", "googletagmanager_gtm.js"),
    ("googletagmanager.com", "/gtag/js*", "googletagmanager_gtm.js"),
    ("googlesyndication.com", "/adsbygoogle.js", "googlesyndication_adsbygoogle.js"),
    ("imasdk.googleapis.com", "/ima3.js", "google-ima.js"),
    ("connect.facebook.net", "/fbevents.js", "facebook_fbevents.js"),
    ("scorecardresearch.com", "/beacon.js", "scorecardresearch_beacon.js"),
    ("amazon-adsystem.com", "/apstag.js", "amazon_apstag.js"),
    ("outbrain.com", "/outbrain.js", "outbrain_widget.js"),
];

/// The stand-in script for a blocked tracker script, when one is known.
///
/// A page that loads Google Analytics, Tag Manager, AdSense, Facebook's pixel and the like
/// often calls into it later (`ga(..., {hitCallback})`, `dataLayer.push({eventCallback})`,
/// `adsbygoogle.push(...)`). When the request is blocked those calls throw or never call
/// back, and links or forms that wait for the callback stop working. Running the stub in
/// place of the blocked script keeps the page working while nothing reaches the tracker.
pub fn script_surrogate(host: &str, path: &str) -> Option<&'static str> {
    static REGISTRY: std::sync::OnceLock<SurrogateRegistry> = std::sync::OnceLock::new();
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let path = path.to_ascii_lowercase();
    let name = SCRIPT_SURROGATES.iter().find_map(|&(suffix, rule, name)| {
        let host_ok = host == suffix || host.ends_with(&format!(".{suffix}"));
        let path_ok = match rule.strip_suffix('*') {
            Some(prefix) => path.starts_with(prefix),
            None => path.ends_with(rule),
        };
        (host_ok && path_ok).then_some(name)
    })?;
    REGISTRY.get_or_init(SurrogateRegistry::new).resolve(name)?.as_text()
}

fn normalize_surrogate_key(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    trimmed
        .strip_prefix("ubo:")
        .or_else(|| trimmed.strip_prefix("adg:"))
        .unwrap_or(&trimmed)
        .to_string()
}

/// Builds a valid uncompressed RGBA PNG (`width` x `height`) with genuine zlib Adler-32
/// and PNG CRC-32 checksums.
fn build_transparent_rgba_png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    // PNG magic signature
    out.extend_from_slice(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

    // IHDR chunk
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // color type RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    append_png_chunk(&mut out, b"IHDR", &ihdr);

    // Raw image scanlines: filter byte (0) + width * 4 zero RGBA bytes per row
    let row_bytes = 1 + (width as usize) * 4;
    let raw_len = row_bytes * (height as usize);
    let raw_data = vec![0u8; raw_len];

    // Stored zlib stream (RFC 1950 + RFC 1951 uncompressed block)
    let mut zlib = Vec::with_capacity(raw_len + 16);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0usize;
    while offset < raw_data.len() {
        let chunk_len = (raw_data.len() - offset).min(65535);
        let is_final = u8::from(offset + chunk_len == raw_data.len());
        zlib.push(is_final);
        let len_u16 = chunk_len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw_data[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    let adler = adler32(&raw_data);
    zlib.extend_from_slice(&adler.to_be_bytes());
    append_png_chunk(&mut out, b"IDAT", &zlib);

    // IEND chunk
    append_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn append_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32_ieee(&crc_input).to_be_bytes());
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in bytes {
        a = (a + u32::from(byte)) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

// ============================================================================
// 8. CNAME Uncloaking & Stateful Bounce-Tracking Mitigation
// ============================================================================

/// DNS CNAME lookup abstraction allowing pluggable platform or async-cached resolvers.
pub trait CnameResolver {
    /// Returns `(canonical_target, ttl_seconds)` if `host` has a CNAME record.
    fn lookup_cname(&self, host: &str) -> Option<(String, u64)>;
}

/// Thread-safe-friendly in-memory CNAME map for deterministic DNS uncloaking and testing.
#[derive(Debug, Clone, Default)]
pub struct InMemoryCnameResolver {
    records: HashMap<String, (String, u64)>,
}

impl InMemoryCnameResolver {
    /// Creates an empty in-memory CNAME table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts `alias -> (canonical_target, ttl_secs)`.
    pub fn insert(&mut self, alias: &str, canonical_target: &str, ttl_secs: u64) {
        let a = normalize_hostname(alias);
        let t = normalize_hostname(canonical_target);
        if !a.is_empty() && !t.is_empty() {
            self.records.insert(a, (t, ttl_secs));
        }
    }
}

impl CnameResolver for InMemoryCnameResolver {
    fn lookup_cname(&self, host: &str) -> Option<(String, u64)> {
        let norm = normalize_hostname(host);
        self.records.get(&norm).cloned()
    }
}

/// Cached DNS CNAME resolution record with TTL expiration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CnameCacheEntry {
    pub chain: Vec<String>,
    pub expires_at_ms: u64,
    pub hit_count: u64,
}

/// Outcome of uncloaking a first-party subdomain against CNAME tracker lists and filter rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CnameResolutionResult {
    pub original_host: String,
    pub uncloaked_host: String,
    pub chain: Vec<String>,
    pub is_cloaked_third_party: bool,
    pub matched_tracker_suffix: Option<String>,
    pub matched_filter_rule: Option<String>,
    pub should_block: bool,
    pub strip_set_cookie: bool,
    pub cap_cookie_ttl_secs: Option<u64>,
    pub from_cache: bool,
}

/// Brave/NextDNS/uBO-style CNAME Uncloaking engine.
///
/// Resolves multi-hop CNAME chains (`metrics.site.com -> edge.proxy.net -> t.eulerian.net`),
/// filters safe first-party and generic CDN hops, checks against known tracker CNAME
/// suffixes and compiled `ShieldFilterEngine` rules, and enforces cookie TTL caps.
#[derive(Debug, Clone)]
pub struct CnameUncloaker {
    ps: PublicSuffixMatcher,
    tracker_suffixes: Vec<String>,
    cdn_safelist_suffixes: Vec<String>,
    cache: HashMap<String, CnameCacheEntry>,
    max_hops: usize,
    default_cookie_cap_secs: u64,
}

impl Default for CnameUncloaker {
    fn default() -> Self {
        Self::new()
    }
}

impl CnameUncloaker {
    /// Constructs a `CnameUncloaker` preloaded with 60+ well-known CNAME-cloaking tracker
    /// suffixes and standard CDN infrastructure safelist suffixes.
    pub fn new() -> Self {
        const TRACKER_SUFFIXES: &[&str] = &[
            "eulerian.net",
            "omtrdc.net",
            "2o7.net",
            "adobedc.net",
            "dnsdelegation.io",
            "criteo.com",
            "criteo.net",
            "pardot.com",
            "eloqua.com",
            "actonsoftware.com",
            "webtrekk.net",
            "wt-eu02.net",
            "aticdn.net",
            "tagcommander.com",
            "wizaly.com",
            "kwyq.io",
            "keywee.co",
            "bkrtx.com",
            "exacttarget.com",
            "mktoweb.com",
            "mktoedge.com",
            "hs-sites.com",
            "hs-analytics.net",
            "hubspot.net",
            "segment.io",
            "segment.com",
            "branch.io",
            "app.link",
            "adjust.com",
            "appsflyer.com",
            "kochava.com",
            "plausible.io",
            "posthog.com",
            "amplitude.com",
            "mixpanel.com",
            "snowplowanalytics.com",
            "tealiumiq.com",
            "kameleoon.eu",
            "abtasty.com",
            "optimizely.com",
            "fullstory.com",
            "hotjar.com",
            "mouseflow.com",
            "clarity.ms",
            "doubleclick.net",
            "adnxs.com",
            "pubmatic.com",
            "rubiconproject.com",
            "openx.net",
            "casalemedia.com",
            "affili.net",
            "engenius.net",
            "ingenious.cloud",
            "commander1.com",
            "trbo.com",
            "piano.io",
            "tinypass.com",
            "parsely.com",
            "chartbeat.net",
            "bounceexchange.com",
            "rkdms.com",
            "at-o.net",
            "storetail.io",
            "extole.io",
            "impactradius-event.com",
        ];

        const CDN_SAFELIST: &[&str] = &[
            "cloudfront.net",
            "fastly.net",
            "fastlylb.net",
            "edgekey.net",
            "edgesuite.net",
            "akamaiedge.net",
            "akadns.net",
            "cloudflare.net",
            "cdn.cloudflare.net",
            "azureedge.net",
            "trafficmanager.net",
            "googleusercontent.com",
            "ghs.googlehosted.com",
            "herokudns.com",
            "netlify.app",
            "vercel-dns.com",
        ];

        Self {
            ps: PublicSuffixMatcher::new(),
            tracker_suffixes: TRACKER_SUFFIXES.iter().map(|s| (*s).to_string()).collect(),
            cdn_safelist_suffixes: CDN_SAFELIST.iter().map(|s| (*s).to_string()).collect(),
            cache: HashMap::new(),
            max_hops: 8,
            default_cookie_cap_secs: 7 * 24 * 3600,
        }
    }

    /// Registers an additional CNAME tracker domain suffix.
    pub fn add_tracker_suffix(&mut self, suffix: &str) {
        let norm = normalize_hostname(suffix);
        if !norm.is_empty() && !self.tracker_suffixes.iter().any(|s| s == &norm) {
            self.tracker_suffixes.push(norm);
        }
    }

    /// Sets maximum CNAME hop depth (clamped to `1..=16`).
    pub fn set_max_hops(&mut self, max_hops: usize) {
        self.max_hops = max_hops.clamp(1, 16);
    }

    /// Returns number of cached CNAME chains.
    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    /// Clears all cached CNAME entries.
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    /// Uncloaks `request_url` on `first_party_host` using `resolver` and optional `engine`,
    /// maintaining TTL cache state relative to `now_ms`.
    pub fn uncloak_request<R: CnameResolver>(
        &mut self,
        request_url: &str,
        first_party_host: &str,
        resource_type: ResourceTypeMask,
        resolver: &R,
        engine: Option<&ShieldFilterEngine>,
        now_ms: u64,
    ) -> CnameResolutionResult {
        let parsed = ParsedUrlView::parse(request_url);
        let orig_host = parsed.host.clone();
        let fp_reg = self.ps.registrable_domain(first_party_host);

        let (chain, from_cache) = self.resolve_chain(&orig_host, resolver, now_ms);
        let uncloaked_host = chain.last().cloned().unwrap_or_else(|| orig_host.clone());

        if uncloaked_host == orig_host {
            return CnameResolutionResult {
                original_host: orig_host,
                uncloaked_host,
                chain,
                is_cloaked_third_party: false,
                matched_tracker_suffix: None,
                matched_filter_rule: None,
                should_block: false,
                strip_set_cookie: false,
                cap_cookie_ttl_secs: None,
                from_cache,
            };
        }

        let uncloaked_reg = self.ps.registrable_domain(&uncloaked_host);
        let is_same_party = !fp_reg.is_empty() && uncloaked_reg == fp_reg;
        if is_same_party {
            return CnameResolutionResult {
                original_host: orig_host,
                uncloaked_host,
                chain,
                is_cloaked_third_party: false,
                matched_tracker_suffix: None,
                matched_filter_rule: None,
                should_block: false,
                strip_set_cookie: false,
                cap_cookie_ttl_secs: None,
                from_cache,
            };
        }

        let is_cdn = self
            .cdn_safelist_suffixes
            .iter()
            .any(|cdn| host_is_sub_or_equal(&uncloaked_host, cdn));

        // Check every non-origin hop in the chain against tracker suffixes
        let mut matched_tracker_suffix: Option<String> = None;
        for hop in &chain {
            if let Some(sfx) = self
                .tracker_suffixes
                .iter()
                .find(|s| host_is_sub_or_equal(hop, s))
            {
                matched_tracker_suffix = Some(sfx.clone());
                break;
            }
        }

        // Check uncloaked target host/URL against compiled ShieldFilterEngine as a 3p request
        let mut matched_filter_rule: Option<String> = None;
        let mut engine_blocks = false;
        if let Some(eng) = engine {
            for hop in chain.iter().skip(1) {
                let mut synth_view = parsed.clone();
                synth_view.host = hop.clone();
                let scheme = if parsed.scheme.is_empty() {
                    "https"
                } else {
                    parsed.scheme.as_str()
                };
                synth_view.raw = format!(
                    "{scheme}://{hop}{}{}",
                    parsed.path,
                    parsed
                        .query
                        .as_ref()
                        .map(|q| format!("?{q}"))
                        .unwrap_or_default()
                );
                let ctx = RequestContext {
                    url: &synth_view,
                    source_host: first_party_host,
                    resource_type,
                    is_third_party: true,
                };
                let decision = eng.evaluate_request(&ctx);
                if decision.blocked {
                    engine_blocks = true;
                    matched_filter_rule = decision.matched_rule;
                    break;
                }
            }
        }

        let should_block = matched_tracker_suffix.is_some() || engine_blocks;
        let is_cloaked_third_party = !is_cdn || should_block;

        CnameResolutionResult {
            original_host: orig_host,
            uncloaked_host,
            chain,
            is_cloaked_third_party,
            matched_tracker_suffix,
            matched_filter_rule,
            should_block,
            strip_set_cookie: should_block,
            cap_cookie_ttl_secs: if is_cloaked_third_party && !should_block {
                Some(self.default_cookie_cap_secs)
            } else {
                None
            },
            from_cache,
        }
    }

    fn resolve_chain<R: CnameResolver>(
        &mut self,
        start_host: &str,
        resolver: &R,
        now_ms: u64,
    ) -> (Vec<String>, bool) {
        let norm = normalize_hostname(start_host);
        if norm.is_empty() {
            return (Vec::new(), false);
        }

        if let Some(entry) = self.cache.get_mut(&norm)
            && now_ms < entry.expires_at_ms
        {
            entry.hit_count += 1;
            return (entry.chain.clone(), true);
        }

        let mut chain = vec![norm.clone()];
        let mut seen: HashSet<String> = HashSet::new();
        seen.insert(norm.clone());
        let mut min_ttl_secs: u64 = 300;
        let mut cur = norm.clone();

        for _ in 0..self.max_hops {
            let Some((target, ttl)) = resolver.lookup_cname(&cur) else {
                break;
            };
            let target_norm = normalize_hostname(&target);
            if target_norm.is_empty() || !seen.insert(target_norm.clone()) {
                break;
            }
            min_ttl_secs = min_ttl_secs.min(ttl.max(1));
            chain.push(target_norm.clone());
            cur = target_norm;
        }

        let expires_at_ms = now_ms.saturating_add(min_ttl_secs.saturating_mul(1000));
        self.cache.insert(
            norm,
            CnameCacheEntry {
                chain: chain.clone(),
                expires_at_ms,
                hit_count: 1,
            },
        );
        (chain, false)
    }
}

/// Kind of stateful storage operation observed during a redirect hop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StorageAccessKind {
    CookieWrite,
    LocalStorage,
    IndexedDb,
    CacheStorage,
    ServiceWorker,
}

/// Mechanism causing a navigation redirect hop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectKind {
    Http3xx,
    ClientSideScript,
    MetaRefresh,
}

/// Single hop in a navigation redirect chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationHop {
    pub url: String,
    pub redirect_kind: Option<RedirectKind>,
    pub dwell_time_ms: u64,
    pub wrote_state: Vec<StorageAccessKind>,
    pub had_user_interaction: bool,
}

/// Complete navigation chain from `initiator_url` through zero or more hops to `final_url`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedirectChain {
    pub initiator_url: String,
    pub hops: Vec<NavigationHop>,
    pub final_url: String,
    pub timestamp_ms: u64,
}

/// Recorded bounce-tracking telemetry for an eTLD+1 site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BounceTrackerRecord {
    pub site: String,
    pub first_bounce_ms: u64,
    pub last_bounce_ms: u64,
    pub bounce_count: u64,
    pub storage_kinds: BTreeSet<StorageAccessKind>,
    pub last_user_activation_ms: Option<u64>,
    pub exemption_reason: Option<String>,
}

/// Policy decision for a tracked bounce domain during a purge evaluation cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoragePurgeDecision {
    /// Eligible for immediate storage purging (stateful bounce without user activation or exemption).
    PurgeAll {
        site: String,
        bounce_count: u64,
        partitions: Vec<StorageAccessKind>,
    },
    /// Preserved because the user interacted with this site within the interaction grace window.
    KeepUserInteracted {
        site: String,
        last_activation_ms: u64,
    },
    /// Preserved due to explicit exemption (WebAuthn, installed PWA, user permission).
    KeepExempted { site: String, reason: String },
    /// Observed as stateful bounce, waiting for `purge_grace_period_ms` to elapse.
    PendingGraceWindow { site: String, remaining_ms: u64 },
    /// Site did not perform stateful bounce tracking.
    NotStatefulBounce { site: String },
}

/// Summary report emitted after executing a bounce-tracking purge cycle.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BouncePurgeSummary {
    pub purged_sites: Vec<String>,
    pub preserved_interacted: Vec<String>,
    pub preserved_exempted: Vec<String>,
    pub pending_grace: Vec<String>,
    pub total_partitions_cleared: usize,
}

/// Stateful Bounce-Tracking Mitigation Engine (Chromium/Brave Bounce Tracking Mitigation spec).
///
/// Tracks intermediate navigation hops that read/write cookies or site storage without
/// genuine user activation, enforces a configurable grace period, and emits deterministic
/// `StoragePurgeDecision` verdicts to wipe cross-site tracking state.
#[derive(Debug, Clone)]
pub struct BounceTrackingDefender {
    ps: PublicSuffixMatcher,
    records: BTreeMap<String, BounceTrackerRecord>,
    user_activations: HashMap<String, u64>,
    exemptions: HashMap<String, String>,
    user_activation_ttl_ms: u64,
    purge_grace_period_ms: u64,
    client_bounce_dwell_threshold_ms: u64,
}

impl Default for BounceTrackingDefender {
    fn default() -> Self {
        Self::new()
    }
}

impl BounceTrackingDefender {
    /// Creates a `BounceTrackingDefender` with standard browser defaults:
    /// - 45-day user activation TTL
    /// - 1-hour (3,600,000 ms) purge grace window
    /// - 10-second (10,000 ms) client-side bounce dwell window
    pub fn new() -> Self {
        Self {
            ps: PublicSuffixMatcher::new(),
            records: BTreeMap::new(),
            user_activations: HashMap::new(),
            exemptions: HashMap::new(),
            user_activation_ttl_ms: 45 * 24 * 3600 * 1000,
            purge_grace_period_ms: 3600 * 1000,
            client_bounce_dwell_threshold_ms: 10_000,
        }
    }

    /// Configures custom grace period, user-activation lifetime, and client bounce dwell threshold.
    pub fn with_timings(
        mut self,
        purge_grace_period_ms: u64,
        user_activation_ttl_ms: u64,
        client_bounce_dwell_threshold_ms: u64,
    ) -> Self {
        self.purge_grace_period_ms = purge_grace_period_ms;
        self.user_activation_ttl_ms = user_activation_ttl_ms;
        self.client_bounce_dwell_threshold_ms = client_bounce_dwell_threshold_ms;
        self
    }

    /// Records a genuine user interaction (click/tap/key/form submit) on `url_or_host`.
    pub fn record_user_activation(&mut self, url_or_host: &str, timestamp_ms: u64) {
        let site = self.extract_site(url_or_host);
        if site.is_empty() {
            return;
        }
        let slot = self.user_activations.entry(site.clone()).or_insert(0);
        if timestamp_ms > *slot {
            *slot = timestamp_ms;
        }
        if let Some(rec) = self.records.get_mut(&site) {
            rec.last_user_activation_ms = Some(*slot);
        }
    }

    /// Grants an explicit exemption (e.g. WebAuthn SSO, installed PWA, notification permission).
    pub fn grant_exemption(&mut self, url_or_host: &str, reason: &str) {
        let site = self.extract_site(url_or_host);
        if site.is_empty() {
            return;
        }
        self.exemptions.insert(site.clone(), reason.to_string());
        if let Some(rec) = self.records.get_mut(&site) {
            rec.exemption_reason = Some(reason.to_string());
        }
    }

    /// Revokes a previously granted exemption.
    pub fn revoke_exemption(&mut self, url_or_host: &str) {
        let site = self.extract_site(url_or_host);
        self.exemptions.remove(&site);
        if let Some(rec) = self.records.get_mut(&site) {
            rec.exemption_reason = None;
        }
    }

    /// Records a standalone storage write for `url_or_host` if it is already suspected or active.
    pub fn record_storage_access(
        &mut self,
        url_or_host: &str,
        kind: StorageAccessKind,
        timestamp_ms: u64,
    ) {
        let site = self.extract_site(url_or_host);
        if site.is_empty() {
            return;
        }
        if let Some(rec) = self.records.get_mut(&site) {
            rec.storage_kinds.insert(kind);
            rec.last_bounce_ms = rec.last_bounce_ms.max(timestamp_ms);
        }
    }

    /// Inspects a completed `RedirectChain` and records any intermediate stateful bounce sites.
    /// Returns the list of bounce eTLD+1 sites flagged in this chain.
    pub fn evaluate_redirect_chain(&mut self, chain: &RedirectChain) -> Vec<String> {
        let init_site = self.extract_site(&chain.initiator_url);
        let final_site = self.extract_site(&chain.final_url);
        let mut flagged = Vec::new();

        for hop in &chain.hops {
            let hop_site = self.extract_site(&hop.url);
            if hop_site.is_empty() || hop_site == init_site || hop_site == final_site {
                continue;
            }
            if hop.had_user_interaction {
                self.record_user_activation(&hop_site, chain.timestamp_ms);
                continue;
            }
            let is_fast_bounce = match hop.redirect_kind {
                Some(RedirectKind::Http3xx) => true,
                Some(RedirectKind::ClientSideScript | RedirectKind::MetaRefresh) => {
                    hop.dwell_time_ms <= self.client_bounce_dwell_threshold_ms
                }
                None => false,
            };
            if !is_fast_bounce || hop.wrote_state.is_empty() {
                continue;
            }

            let last_act = self.user_activations.get(&hop_site).copied();
            let ex_reason = self.exemptions.get(&hop_site).cloned();

            let rec = self
                .records
                .entry(hop_site.clone())
                .or_insert_with(|| BounceTrackerRecord {
                    site: hop_site.clone(),
                    first_bounce_ms: chain.timestamp_ms,
                    last_bounce_ms: chain.timestamp_ms,
                    bounce_count: 0,
                    storage_kinds: BTreeSet::new(),
                    last_user_activation_ms: last_act,
                    exemption_reason: ex_reason.clone(),
                });
            rec.bounce_count += 1;
            rec.last_bounce_ms = rec.last_bounce_ms.max(chain.timestamp_ms);
            rec.last_user_activation_ms = last_act;
            rec.exemption_reason = ex_reason;
            for &sk in &hop.wrote_state {
                rec.storage_kinds.insert(sk);
            }
            if !flagged.contains(&hop_site) {
                flagged.push(hop_site);
            }
        }
        flagged
    }

    /// Evaluates a single site against current bounce state and `now_ms`.
    pub fn decision_for_site(&self, url_or_host: &str, now_ms: u64) -> StoragePurgeDecision {
        let site = self.extract_site(url_or_host);
        let Some(rec) = self.records.get(&site) else {
            return StoragePurgeDecision::NotStatefulBounce { site };
        };
        self.evaluate_record(rec, now_ms)
    }

    /// Computes `StoragePurgeDecision` verdicts for all currently tracked bounce sites.
    pub fn collect_purge_decisions(&self, now_ms: u64) -> Vec<StoragePurgeDecision> {
        self.records
            .values()
            .map(|rec| self.evaluate_record(rec, now_ms))
            .collect()
    }

    /// Executes a purge cycle at `now_ms`, removing purged sites from tracking state
    /// and returning a detailed `BouncePurgeSummary`.
    pub fn execute_purge_cycle(&mut self, now_ms: u64) -> BouncePurgeSummary {
        let decisions = self.collect_purge_decisions(now_ms);
        let mut summary = BouncePurgeSummary::default();

        for dec in decisions {
            match dec {
                StoragePurgeDecision::PurgeAll {
                    site, partitions, ..
                } => {
                    summary.total_partitions_cleared += partitions.len();
                    self.records.remove(&site);
                    summary.purged_sites.push(site);
                }
                StoragePurgeDecision::KeepUserInteracted { site, .. } => {
                    summary.preserved_interacted.push(site);
                }
                StoragePurgeDecision::KeepExempted { site, .. } => {
                    summary.preserved_exempted.push(site);
                }
                StoragePurgeDecision::PendingGraceWindow { site, .. } => {
                    summary.pending_grace.push(site);
                }
                StoragePurgeDecision::NotStatefulBounce { .. } => {}
            }
        }
        summary
    }

    /// Returns number of tracked suspect bounce sites.
    pub fn tracked_site_count(&self) -> usize {
        self.records.len()
    }

    fn evaluate_record(&self, rec: &BounceTrackerRecord, now_ms: u64) -> StoragePurgeDecision {
        if let Some(ref reason) = rec.exemption_reason {
            return StoragePurgeDecision::KeepExempted {
                site: rec.site.clone(),
                reason: reason.clone(),
            };
        }
        if let Some(act_ms) = rec.last_user_activation_ms
            && now_ms.saturating_sub(act_ms) <= self.user_activation_ttl_ms
        {
            return StoragePurgeDecision::KeepUserInteracted {
                site: rec.site.clone(),
                last_activation_ms: act_ms,
            };
        }
        let elapsed = now_ms.saturating_sub(rec.first_bounce_ms);
        if elapsed < self.purge_grace_period_ms {
            return StoragePurgeDecision::PendingGraceWindow {
                site: rec.site.clone(),
                remaining_ms: self.purge_grace_period_ms - elapsed,
            };
        }
        StoragePurgeDecision::PurgeAll {
            site: rec.site.clone(),
            bounce_count: rec.bounce_count,
            partitions: rec.storage_kinds.iter().copied().collect(),
        }
    }

    fn extract_site(&self, url_or_host: &str) -> String {
        let host = if url_or_host.contains("://") || url_or_host.contains('/') {
            ParsedUrlView::parse(url_or_host).host
        } else {
            normalize_hostname(url_or_host)
        };
        self.ps.registrable_domain(&host)
    }
}

// ============================================================================
// 9. Anti-Fingerprinting Shield (Faraday Perturbations & Entropy Capping)
// ============================================================================

/// Protection aggressiveness tier for Nirvana Anti-Fingerprinting Shield.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum FingerprintTier {
    /// Fingerprinting protections disabled (raw hardware/canvas/audio outputs).
    Off,
    /// Brave-style Standard Faraday defense: session+origin-salted deterministic Canvas/Audio
    /// noise, hardware bucketing, and system-font allowlisting with minimal web breakage.
    #[default]
    Standard,
    /// Strict Faraday defense: tighter entropy caps, normalized WebGL vendor/renderer, fixed
    /// navigator buckets, strict baseline font allowlist, and viewport-clamped screen metrics.
    Strict,
}

/// Deterministic session/origin-salted seed for Canvas 2D Faraday perturbations
/// (`getImageData`, `toDataURL`, `measureText`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasNoiseSeed {
    pub origin: String,
    pub seed_u64: u64,
    pub tier: FingerprintTier,
}

impl CanvasNoiseSeed {
    /// Derives a deterministic seed from `session_salt`, normalized `origin`, and `"canvas2d"`.
    pub fn derive(session_salt: &[u8; 16], origin: &str, tier: FingerprintTier) -> Self {
        let sip = SipHash24::from_key_bytes(session_salt);
        let norm_origin = origin.trim().to_ascii_lowercase();
        let seed_u64 = sip.hash_labeled_parts(&[b"canvas2d", norm_origin.as_bytes()]);
        Self {
            origin: norm_origin,
            seed_u64,
            tier,
        }
    }

    /// Applies deterministic Faraday perturbations in-place to an RGBA8 pixel buffer
    /// (modeled on Brave's `getImageData` / `toDataURL` Faraday defense).
    ///
    /// - `FingerprintTier::Off`: buffer is untouched.
    /// - Preserves fully transparent pixels (`alpha == 0`) so layout masks stay crisp.
    /// - Perturbs RGB channels by deterministic `[-2..=2]` (Standard) or `[-4..=4]` (Strict)
    ///   at sparse, deterministically chosen pixel positions so the output is visually
    ///   indistinguishable yet produces a unique per-(session, origin) canvas hash.
    pub fn perturb_rgba_buffer(&self, rgba: &mut [u8], width: u32, height: u32) -> usize {
        if self.tier == FingerprintTier::Off || rgba.len() < 4 || width == 0 || height == 0 {
            return 0;
        }
        let mut prng = Xoshiro256PlusPlus::from_seed(
            self.seed_u64 ^ (u64::from(width) << 32) ^ u64::from(height),
        );
        let total_pixels = rgba.len() / 4;
        let stride = match self.tier {
            FingerprintTier::Off => return 0,
            FingerprintTier::Standard => (total_pixels / 32).clamp(1, 17),
            FingerprintTier::Strict => (total_pixels / 64).clamp(1, 7),
        };
        let max_delta: i16 = match self.tier {
            FingerprintTier::Off => 0,
            FingerprintTier::Standard => 2,
            FingerprintTier::Strict => 4,
        };

        let mut modified_channels = 0usize;
        let offset = (prng.next_u64() as usize) % stride;
        let mut px = offset;
        while px < total_pixels {
            let base = px * 4;
            let alpha = rgba[base + 3];
            if alpha > 0 {
                let channel = (prng.next_u64() % 3) as usize;
                let mag = ((prng.next_u64() % (max_delta as u64)) + 1) as i16;
                let sign = if (prng.next_u64() & 1) == 0 { 1 } else { -1 };
                let orig = i16::from(rgba[base + channel]);
                let nudged = if orig + sign * mag > 255 || orig + sign * mag < 0 {
                    (orig - sign * mag).clamp(0, 255)
                } else {
                    orig + sign * mag
                };
                if nudged as u8 != rgba[base + channel] {
                    rgba[base + channel] = nudged as u8;
                    modified_channels += 1;
                }
            }
            px += stride;
        }
        modified_channels
    }

    /// Generates a perturbed copy of an encoded `toDataURL()` payload or pixel slice
    /// without mutating the caller's slice.
    pub fn perturb_to_data_url_rgba(&self, rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
        let mut copy = rgba.to_vec();
        self.perturb_rgba_buffer(&mut copy, width, height);
        copy
    }

    /// Applies deterministic sub-pixel jitter to `CanvasRenderingContext2D::measureText` width.
    pub fn perturb_text_width(&self, raw_width: f64, text: &str) -> f64 {
        if self.tier == FingerprintTier::Off || raw_width <= 0.0 {
            return raw_width;
        }
        let text_hash = fnv1a_64(text.as_bytes());
        let mut prng = Xoshiro256PlusPlus::from_seed(self.seed_u64 ^ text_hash);
        let scale = match self.tier {
            FingerprintTier::Off => 0.0,
            FingerprintTier::Standard => 1e-4,
            FingerprintTier::Strict => 5e-4,
        };
        raw_width + prng.next_signed_f64() * scale
    }
}

/// Normalized `AudioContext` timing & hardware metadata returned under Faraday defense.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioContextNormalizedProps {
    pub sample_rate: f64,
    pub base_latency: f64,
    pub output_latency: f64,
    pub max_channel_count: u32,
}

/// Deterministic session/origin-salted WebAudio Faraday perturbation profile
/// for `AnalyserNode` and `AudioBuffer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebAudioNoiseProfile {
    pub origin: String,
    pub seed_u64: u64,
    pub tier: FingerprintTier,
}

impl WebAudioNoiseProfile {
    /// Derives a WebAudio noise profile for `(session_salt, origin, tier)`.
    pub fn derive(session_salt: &[u8; 16], origin: &str, tier: FingerprintTier) -> Self {
        let sip = SipHash24::from_key_bytes(session_salt);
        let norm_origin = origin.trim().to_ascii_lowercase();
        let seed_u64 = sip.hash_labeled_parts(&[b"webaudio", norm_origin.as_bytes()]);
        Self {
            origin: norm_origin,
            seed_u64,
            tier,
        }
    }

    /// Perturbs `AnalyserNode::getFloatFrequencyData` / `getFloatTimeDomainData` buffers
    /// deterministically using Faraday micro-noise.
    pub fn perturb_analyser_float_data(&self, bins: &mut [f32]) -> usize {
        if self.tier == FingerprintTier::Off || bins.is_empty() {
            return 0;
        }
        let mut prng = Xoshiro256PlusPlus::from_seed(self.seed_u64 ^ (bins.len() as u64));
        let epsilon = match self.tier {
            FingerprintTier::Off => 0.0,
            FingerprintTier::Standard => 1.5e-5_f64,
            FingerprintTier::Strict => 1.5e-4_f64,
        };
        let mut count = 0usize;
        for sample in bins.iter_mut() {
            if sample.is_finite() {
                let delta = (prng.next_signed_f64() * epsilon) as f32;
                *sample += delta;
                count += 1;
            }
        }
        count
    }

    /// Perturbs `AnalyserNode::getByteFrequencyData` / `getByteTimeDomainData` buffers.
    pub fn perturb_analyser_byte_data(&self, bins: &mut [u8]) -> usize {
        if self.tier == FingerprintTier::Off || bins.is_empty() {
            return 0;
        }
        let mut prng =
            Xoshiro256PlusPlus::from_seed(self.seed_u64 ^ 0xa5a5_5a5a_u64 ^ (bins.len() as u64));
        let step = match self.tier {
            FingerprintTier::Off => return 0,
            FingerprintTier::Standard => 8,
            FingerprintTier::Strict => 4,
        };
        let mut touched = 0usize;
        let mut i = (prng.next_u64() as usize) % step;
        while i < bins.len() {
            let sign: i16 = if (prng.next_u64() & 1) == 0 { 1 } else { -1 };
            let cur = i16::from(bins[i]);
            let next = (cur + sign).clamp(0, 255) as u8;
            if next != bins[i] {
                bins[i] = next;
                touched += 1;
            }
            i += step;
        }
        touched
    }

    /// Perturbs `AudioBuffer::getChannelData` PCM samples deterministically.
    pub fn perturb_channel_samples(&self, channel_idx: u32, samples: &mut [f32]) -> usize {
        if self.tier == FingerprintTier::Off || samples.is_empty() {
            return 0;
        }
        let mut prng = Xoshiro256PlusPlus::from_seed(
            self.seed_u64 ^ u64::from(channel_idx).wrapping_mul(0x9e37_79b9_7f4a_7c15),
        );
        let epsilon = match self.tier {
            FingerprintTier::Off => 0.0,
            FingerprintTier::Standard => 2.0e-6_f64,
            FingerprintTier::Strict => 2.0e-5_f64,
        };
        let mut count = 0usize;
        for s in samples.iter_mut() {
            if s.is_finite() {
                let delta = (prng.next_signed_f64() * epsilon) as f32;
                *s = (*s + delta).clamp(-1.0, 1.0);
                count += 1;
            }
        }
        count
    }

    /// Returns normalized `AudioContext` properties, bucketing hardware latencies & sample rates.
    pub fn normalized_context_props(
        &self,
        raw_sample_rate: f64,
        raw_base_latency: f64,
        raw_output_latency: f64,
        raw_channels: u32,
    ) -> AudioContextNormalizedProps {
        match self.tier {
            FingerprintTier::Off => AudioContextNormalizedProps {
                sample_rate: raw_sample_rate,
                base_latency: raw_base_latency,
                output_latency: raw_output_latency,
                max_channel_count: raw_channels,
            },
            FingerprintTier::Standard => AudioContextNormalizedProps {
                sample_rate: if raw_sample_rate >= 48_000.0 {
                    48_000.0
                } else {
                    44_100.0
                },
                base_latency: (raw_base_latency * 100.0).round() / 100.0,
                output_latency: (raw_output_latency * 100.0).round() / 100.0,
                max_channel_count: raw_channels.min(2),
            },
            FingerprintTier::Strict => AudioContextNormalizedProps {
                sample_rate: 48_000.0,
                base_latency: 0.01,
                output_latency: 0.02,
                max_channel_count: 2,
            },
        }
    }
}

/// WebGL fingerprint normalization profile (`WEBGL_debug_renderer_info` & capability clamping).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebGlSpoofProfile {
    pub unmasked_vendor: String,
    pub unmasked_renderer: String,
    pub max_texture_size: u32,
    pub max_renderbuffer_size: u32,
    pub max_viewport_dims: (u32, u32),
    pub max_vertex_attribs: u32,
    pub max_texture_image_units: u32,
    pub read_pixels_seed: u64,
    pub tier: FingerprintTier,
}

impl WebGlSpoofProfile {
    /// Builds a normalized WebGL parameter profile from raw hardware capabilities and tier.
    pub fn build(
        session_salt: &[u8; 16],
        origin: &str,
        raw_vendor: &str,
        raw_renderer: &str,
        raw_max_texture: u32,
        tier: FingerprintTier,
    ) -> Self {
        let sip = SipHash24::from_key_bytes(session_salt);
        let read_pixels_seed =
            sip.hash_labeled_parts(&[b"webgl", origin.trim().to_ascii_lowercase().as_bytes()]);
        match tier {
            FingerprintTier::Off => Self {
                unmasked_vendor: raw_vendor.to_string(),
                unmasked_renderer: raw_renderer.to_string(),
                max_texture_size: raw_max_texture,
                max_renderbuffer_size: raw_max_texture,
                max_viewport_dims: (raw_max_texture, raw_max_texture),
                max_vertex_attribs: 16,
                max_texture_image_units: 16,
                read_pixels_seed,
                tier,
            },
            FingerprintTier::Standard => {
                let capped_tex = if raw_max_texture >= 16_384 {
                    16_384
                } else {
                    8_192
                };
                Self {
                    unmasked_vendor: normalize_webgl_vendor(raw_vendor),
                    unmasked_renderer: format!(
                        "ANGLE ({} Generic GPU Direct3D11/Vulkan)",
                        normalize_webgl_vendor(raw_vendor)
                    ),
                    max_texture_size: capped_tex,
                    max_renderbuffer_size: capped_tex,
                    max_viewport_dims: (capped_tex, capped_tex),
                    max_vertex_attribs: 16,
                    max_texture_image_units: 16,
                    read_pixels_seed,
                    tier,
                }
            }
            FingerprintTier::Strict => Self {
                unmasked_vendor: "Google Inc. (Nirvana)".to_string(),
                unmasked_renderer: "ANGLE (Nirvana Generic GPU, OpenGL ES 3.0)".to_string(),
                max_texture_size: 8_192,
                max_renderbuffer_size: 8_192,
                max_viewport_dims: (8_192, 8_192),
                max_vertex_attribs: 16,
                max_texture_image_units: 16,
                read_pixels_seed,
                tier,
            },
        }
    }

    /// Applies deterministic Faraday noise to `WebGLRenderingContext::readPixels` RGBA output.
    pub fn perturb_read_pixels(&self, rgba: &mut [u8], width: u32, height: u32) -> usize {
        let canvas_proxy = CanvasNoiseSeed {
            origin: String::new(),
            seed_u64: self.read_pixels_seed,
            tier: self.tier,
        };
        canvas_proxy.perturb_rgba_buffer(rgba, width, height)
    }
}

fn normalize_webgl_vendor(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("nvidia") {
        "NVIDIA".to_string()
    } else if lower.contains("amd") || lower.contains("radeon") || lower.contains("ati") {
        "AMD".to_string()
    } else if lower.contains("intel") {
        "Intel".to_string()
    } else if lower.contains("apple") {
        "Apple".to_string()
    } else {
        "Generic".to_string()
    }
}

/// Bucketed screen & viewport metrics capping display/monitor fingerprinting entropy.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenMetricsProfile {
    pub width: u32,
    pub height: u32,
    pub avail_width: u32,
    pub avail_height: u32,
    pub color_depth: u8,
    pub pixel_depth: u8,
    pub device_pixel_ratio: f64,
}

impl ScreenMetricsProfile {
    /// Caps raw screen and viewport dimensions into standard quantized buckets.
    pub fn normalize(
        raw_width: u32,
        raw_height: u32,
        viewport_width: u32,
        viewport_height: u32,
        raw_dpr: f64,
        tier: FingerprintTier,
    ) -> Self {
        match tier {
            FingerprintTier::Off => Self {
                width: raw_width,
                height: raw_height,
                avail_width: raw_width,
                avail_height: raw_height,
                color_depth: 24,
                pixel_depth: 24,
                device_pixel_ratio: raw_dpr,
            },
            FingerprintTier::Standard => {
                // Quantize screen resolution to standard common buckets, never smaller than viewport
                const BUCKETS: &[(u32, u32)] = &[
                    (1280, 720),
                    (1366, 768),
                    (1440, 900),
                    (1536, 864),
                    (1920, 1080),
                    (2560, 1440),
                ];
                let (bw, bh) = BUCKETS
                    .iter()
                    .copied()
                    .find(|&(w, h)| w >= raw_width && h >= raw_height)
                    .unwrap_or((1920, 1080));
                let capped_dpr = if raw_dpr >= 1.5 { 2.0 } else { 1.0 };
                Self {
                    width: bw.max(viewport_width),
                    height: bh.max(viewport_height),
                    avail_width: bw.max(viewport_width),
                    avail_height: bh.max(viewport_height),
                    color_depth: 24,
                    pixel_depth: 24,
                    device_pixel_ratio: capped_dpr,
                }
            }
            FingerprintTier::Strict => {
                // Report screen == inner viewport to eliminate multi-monitor / taskbar leaks
                let vw = viewport_width.max(800);
                let vh = viewport_height.max(600);
                Self {
                    width: vw,
                    height: vh,
                    avail_width: vw,
                    avail_height: vh,
                    color_depth: 24,
                    pixel_depth: 24,
                    device_pixel_ratio: 1.0,
                }
            }
        }
    }
}

/// Raw host navigator/hardware input before fingerprinting spoofing & bucketing.
#[derive(Debug, Clone)]
pub struct RawNavigatorSnapshot {
    pub hardware_concurrency: u32,
    pub device_memory_gb: f64,
    pub platform: String,
    pub user_agent: String,
    pub languages: Vec<String>,
    pub max_touch_points: u32,
    pub screen_width: u32,
    pub screen_height: u32,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub device_pixel_ratio: f64,
}

impl Default for RawNavigatorSnapshot {
    fn default() -> Self {
        Self {
            hardware_concurrency: 16,
            device_memory_gb: 32.0,
            platform: "Win32".to_string(),
            user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".to_string(),
            languages: vec!["en-US".to_string(), "en".to_string(), "fr-FR".to_string()],
            max_touch_points: 0,
            screen_width: 3440,
            screen_height: 1440,
            viewport_width: 1440,
            viewport_height: 900,
            device_pixel_ratio: 1.25,
        }
    }
}

/// Spoofed & bucketed `navigator` + `screen` profile exposed to web content.
#[derive(Debug, Clone, PartialEq)]
pub struct NavigatorSpoofProfile {
    pub tier: FingerprintTier,
    pub hardware_concurrency: u32,
    pub device_memory_gb: f64,
    pub platform: String,
    pub user_agent: String,
    pub languages: Vec<String>,
    pub max_touch_points: u32,
    pub global_privacy_control: bool,
    pub plugins_count: usize,
    pub screen: ScreenMetricsProfile,
}

impl NavigatorSpoofProfile {
    /// Generates a spoofed/bucketed navigator & screen profile for `tier`.
    pub fn from_snapshot(snap: &RawNavigatorSnapshot, tier: FingerprintTier) -> Self {
        let screen = ScreenMetricsProfile::normalize(
            snap.screen_width,
            snap.screen_height,
            snap.viewport_width,
            snap.viewport_height,
            snap.device_pixel_ratio,
            tier,
        );
        match tier {
            FingerprintTier::Off => Self {
                tier,
                hardware_concurrency: snap.hardware_concurrency,
                device_memory_gb: snap.device_memory_gb,
                platform: snap.platform.clone(),
                user_agent: snap.user_agent.clone(),
                languages: snap.languages.clone(),
                max_touch_points: snap.max_touch_points,
                global_privacy_control: false,
                plugins_count: 5,
                screen,
            },
            FingerprintTier::Standard => Self {
                tier,
                hardware_concurrency: bucket_hardware_concurrency(snap.hardware_concurrency),
                device_memory_gb: bucket_device_memory(snap.device_memory_gb),
                platform: normalize_platform_token(&snap.platform),
                user_agent: reduce_user_agent(&snap.user_agent),
                languages: snap.languages.iter().take(2).cloned().collect(),
                max_touch_points: if snap.max_touch_points > 0 { 1 } else { 0 },
                global_privacy_control: true,
                plugins_count: 0,
                screen,
            },
            FingerprintTier::Strict => Self {
                tier,
                hardware_concurrency: 4,
                device_memory_gb: 4.0,
                platform: "Win32".to_string(),
                user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".to_string(),
                languages: vec!["en-US".to_string(), "en".to_string()],
                max_touch_points: 0,
                global_privacy_control: true,
                plugins_count: 0,
                screen,
            },
        }
    }
}

/// Buckets `navigator.hardwareConcurrency` into `{2, 4, 8}` to prevent CPU core counting.
#[inline]
pub fn bucket_hardware_concurrency(raw_cores: u32) -> u32 {
    if raw_cores <= 2 {
        2
    } else if raw_cores <= 4 {
        4
    } else {
        8
    }
}

/// Buckets `navigator.deviceMemory` into `{0.5, 1.0, 2.0, 4.0, 8.0}` per Chromium/Privacy specs.
#[inline]
pub fn bucket_device_memory(raw_gb: f64) -> f64 {
    if raw_gb <= 0.5 {
        0.5
    } else if raw_gb <= 1.0 {
        1.0
    } else if raw_gb <= 2.0 {
        2.0
    } else if raw_gb <= 4.0 {
        4.0
    } else {
        8.0
    }
}

fn normalize_platform_token(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("win") {
        "Win32".to_string()
    } else if lower.contains("mac") {
        "MacIntel".to_string()
    } else if lower.contains("android") {
        "Linux armv8l".to_string()
    } else {
        "Linux x86_64".to_string()
    }
}

fn reduce_user_agent(raw: &str) -> String {
    if raw.contains("Windows") {
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".to_string()
    } else if raw.contains("Macintosh") || raw.contains("Mac OS X") {
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".to_string()
    } else {
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".to_string()
    }
}

/// System-font enumeration filter blocking user-installed unique fonts while allowing
/// OS-standard core fonts and document `@font-face` webfonts.
#[derive(Debug, Clone)]
pub struct FontEnumerationFilter {
    pub tier: FingerprintTier,
    pub seed_u64: u64,
    baseline_fonts: HashSet<String>,
    standard_os_fonts: HashSet<String>,
    document_webfonts: HashSet<String>,
}

impl FontEnumerationFilter {
    /// Builds a `FontEnumerationFilter` for `(session_salt, origin, tier)`.
    pub fn derive(session_salt: &[u8; 16], origin: &str, tier: FingerprintTier) -> Self {
        const BASELINE: &[&str] = &[
            "arial",
            "helvetica",
            "times new roman",
            "times",
            "courier new",
            "courier",
            "verdana",
            "georgia",
            "trebuchet ms",
            "impact",
            "comic sans ms",
            "tahoma",
            "sans-serif",
            "serif",
            "monospace",
            "system-ui",
        ];
        const OS_CORE: &[&str] = &[
            "segoe ui",
            "calibri",
            "cambria",
            "candara",
            "consolas",
            "constantia",
            "corbel",
            "palatino linotype",
            "lucida console",
            "lucida sans unicode",
            "microsoft sans serif",
            "sf pro text",
            "sf pro display",
            "sf mono",
            "helvetica neue",
            "menlo",
            "monaco",
            "avenir",
            "gill sans",
            "roboto",
            "noto sans",
            "noto serif",
            "ubuntu",
            "liberation sans",
            "liberation serif",
            "liberation mono",
            "dejavu sans",
            "dejavu serif",
            "dejavu sans mono",
            "inter",
        ];

        let sip = SipHash24::from_key_bytes(session_salt);
        let seed_u64 =
            sip.hash_labeled_parts(&[b"fonts", origin.trim().to_ascii_lowercase().as_bytes()]);

        let mut baseline_fonts = HashSet::new();
        for &f in BASELINE {
            baseline_fonts.insert(f.to_string());
        }
        let mut standard_os_fonts = baseline_fonts.clone();
        for &f in OS_CORE {
            standard_os_fonts.insert(f.to_string());
        }

        Self {
            tier,
            seed_u64,
            baseline_fonts,
            standard_os_fonts,
            document_webfonts: HashSet::new(),
        }
    }

    /// Registers a document-loaded `@font-face` family so site typography is never broken.
    pub fn allow_document_webfont(&mut self, family: &str) {
        let norm = family.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
        if !norm.is_empty() {
            self.document_webfonts.insert(norm);
        }
    }

    /// Returns `true` if `font_family` is permitted to be reported/probed by the origin.
    pub fn is_font_allowed(&self, font_family: &str) -> bool {
        let norm = font_family
            .trim()
            .trim_matches(['"', '\''])
            .to_ascii_lowercase();
        if norm.is_empty() {
            return false;
        }
        if self.document_webfonts.contains(&norm) {
            return true;
        }
        match self.tier {
            FingerprintTier::Off => true,
            FingerprintTier::Standard => self.standard_os_fonts.contains(&norm),
            FingerprintTier::Strict => self.baseline_fonts.contains(&norm),
        }
    }

    /// Filters a list of probed/queried font families (e.g. `window.queryLocalFonts()`).
    pub fn filter_font_list(&self, candidates: &[&str]) -> Vec<String> {
        candidates
            .iter()
            .filter(|&&name| self.is_font_allowed(name))
            .map(|&name| name.to_string())
            .collect()
    }

    /// Applies deterministic glyph bounding-box jitter in `Strict` / `Standard` modes
    /// to neutralize font-metrics side-channel fingerprinting (`Element.getBoundingClientRect`).
    pub fn perturb_glyph_metric(&self, font_family: &str, raw_advance_px: f64) -> f64 {
        if self.tier == FingerprintTier::Off || raw_advance_px <= 0.0 {
            return raw_advance_px;
        }
        let fh = fnv1a_64_lower(font_family.as_bytes());
        let mut prng = Xoshiro256PlusPlus::from_seed(self.seed_u64 ^ fh);
        let max_jitter = match self.tier {
            FingerprintTier::Off => 0.0,
            FingerprintTier::Standard => 0.002,
            FingerprintTier::Strict => 0.02,
        };
        raw_advance_px + prng.next_signed_f64() * max_jitter
    }
}

/// Top-level Anti-Fingerprinting Shield managing session secrets, site exemptions,
/// and per-origin deterministic Faraday profiles.
#[derive(Debug, Clone)]
pub struct FingerprintDefense {
    session_salt: [u8; 16],
    default_tier: FingerprintTier,
    origin_overrides: HashMap<String, FingerprintTier>,
    raw_navigator: RawNavigatorSnapshot,
}

impl Default for FingerprintDefense {
    fn default() -> Self {
        Self::new([
            0x4e, 0x69, 0x72, 0x76, 0x61, 0x6e, 0x61, 0x53, 0x68, 0x69, 0x65, 0x6c, 0x64, 0x30,
            0x31, 0x21,
        ])
    }
}

impl FingerprintDefense {
    /// Creates a `FingerprintDefense` keyed by a 128-bit ephemeral session secret.
    pub fn new(session_salt: [u8; 16]) -> Self {
        Self {
            session_salt,
            default_tier: FingerprintTier::Standard,
            origin_overrides: HashMap::new(),
            raw_navigator: RawNavigatorSnapshot::default(),
        }
    }

    /// Sets the global default `FingerprintTier`.
    pub fn set_default_tier(&mut self, tier: FingerprintTier) {
        self.default_tier = tier;
    }

    /// Sets a per-origin tier override (e.g. `FingerprintTier::Off` for trusted web apps).
    pub fn set_origin_tier(&mut self, origin_or_host: &str, tier: FingerprintTier) {
        self.origin_overrides
            .insert(origin_or_host.trim().to_ascii_lowercase(), tier);
    }

    /// Configures the underlying host hardware snapshot used for bucketing/spoofing.
    pub fn set_raw_navigator(&mut self, snapshot: RawNavigatorSnapshot) {
        self.raw_navigator = snapshot;
    }

    /// Resolves the effective `FingerprintTier` for `origin_or_host`.
    pub fn effective_tier(&self, origin_or_host: &str) -> FingerprintTier {
        let norm = origin_or_host.trim().to_ascii_lowercase();
        self.origin_overrides
            .get(&norm)
            .copied()
            .unwrap_or(self.default_tier)
    }

    /// Returns the deterministic `CanvasNoiseSeed` for `origin`.
    pub fn canvas_seed_for(&self, origin: &str) -> CanvasNoiseSeed {
        CanvasNoiseSeed::derive(&self.session_salt, origin, self.effective_tier(origin))
    }

    /// Returns the deterministic `WebAudioNoiseProfile` for `origin`.
    pub fn webaudio_profile_for(&self, origin: &str) -> WebAudioNoiseProfile {
        WebAudioNoiseProfile::derive(&self.session_salt, origin, self.effective_tier(origin))
    }

    /// Returns the `WebGlSpoofProfile` for `origin`.
    pub fn webgl_profile_for(
        &self,
        origin: &str,
        raw_vendor: &str,
        raw_renderer: &str,
        raw_max_texture: u32,
    ) -> WebGlSpoofProfile {
        WebGlSpoofProfile::build(
            &self.session_salt,
            origin,
            raw_vendor,
            raw_renderer,
            raw_max_texture,
            self.effective_tier(origin),
        )
    }

    /// Returns the `NavigatorSpoofProfile` for `origin`.
    pub fn navigator_profile_for(&self, origin: &str) -> NavigatorSpoofProfile {
        NavigatorSpoofProfile::from_snapshot(&self.raw_navigator, self.effective_tier(origin))
    }

    /// Returns the `FontEnumerationFilter` for `origin`.
    pub fn font_filter_for(&self, origin: &str) -> FontEnumerationFilter {
        FontEnumerationFilter::derive(&self.session_salt, origin, self.effective_tier(origin))
    }
}

// ============================================================================
// 10. Unified PrivacyShieldCoordinator & Telemetry
// ============================================================================

/// Live telemetry counters across all Privacy Shield subsystems.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShieldTelemetry {
    pub requests_evaluated: u64,
    pub requests_blocked: u64,
    pub requests_allowed_by_exception: u64,
    pub surrogates_served: u64,
    pub tracking_params_stripped: u64,
    pub urls_cleaned: u64,
    pub cname_cloaks_detected: u64,
    pub cname_cloaks_blocked: u64,
    pub bounce_sites_purged: u64,
    pub csp_rules_injected: u64,
}

/// Complete subresource evaluation verdict combining network filter, CNAME uncloaking,
/// `$removeparam` URL sanitization, and `$redirect=` surrogate resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubresourceShieldOutcome {
    pub original_url: String,
    pub sanitized_url: String,
    pub stripped_params: Vec<String>,
    pub blocked: bool,
    pub exception: bool,
    pub important: bool,
    pub surrogate: Option<SurrogateResource>,
    pub cname_result: Option<CnameResolutionResult>,
    pub matched_rule: Option<String>,
    pub csp_directives: Vec<String>,
}

/// Unified orchestrator tying together `ShieldFilterEngine`, `CosmeticFilterEngine`,
/// `UrlTrackerStripper`, `SurrogateRegistry`, `CnameUncloaker`, `BounceTrackingDefender`,
/// and `FingerprintDefense`.
#[derive(Debug, Clone)]
pub struct PrivacyShieldCoordinator {
    pub filter_engine: ShieldFilterEngine,
    pub cosmetic_engine: CosmeticFilterEngine,
    pub url_stripper: UrlTrackerStripper,
    pub surrogates: SurrogateRegistry,
    pub cname_uncloaker: CnameUncloaker,
    pub bounce_defender: BounceTrackingDefender,
    pub fingerprint_defense: FingerprintDefense,
    pub telemetry: ShieldTelemetry,
}

impl Default for PrivacyShieldCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl PrivacyShieldCoordinator {
    /// Creates a new `PrivacyShieldCoordinator` with default Privacy Shield settings.
    pub fn new() -> Self {
        Self {
            filter_engine: ShieldFilterEngine::new(),
            cosmetic_engine: CosmeticFilterEngine::new(),
            url_stripper: UrlTrackerStripper::new(),
            surrogates: SurrogateRegistry::new(),
            cname_uncloaker: CnameUncloaker::new(),
            bounce_defender: BounceTrackingDefender::new(),
            fingerprint_defense: FingerprintDefense::default(),
            telemetry: ShieldTelemetry::default(),
        }
    }

    /// Loads a mixed EasyList / uBO / AdGuard filter list into both network and cosmetic engines.
    pub fn load_mixed_filter_list(&mut self, list_text: &str) -> (usize, usize) {
        let mut net_count = 0usize;
        let mut cos_count = 0usize;
        for line in list_text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('!') || trimmed.starts_with('[') {
                continue;
            }
            if contains_cosmetic_marker(trimmed) {
                if let Ok(true) = self.cosmetic_engine.add_rule_line(trimmed) {
                    cos_count += 1;
                }
            } else if let Ok(true) = self.filter_engine.add_rule_line(trimmed) {
                net_count += 1;
            }
        }
        self.filter_engine.compile();
        (net_count, cos_count)
    }

    /// Evaluates a subresource or navigation request through:
    /// 1. `$removeparam` + built-in tracking parameter stripping
    /// 2. `ShieldFilterEngine` network rule evaluation (with `$redirect=` surrogate resolution)
    /// 3. CNAME uncloaking (when not already blocked or exempted)
    /// 4. `$csp=` injection collection for document/subdocument targets
    pub fn evaluate_subresource<R: CnameResolver>(
        &mut self,
        request_url: &str,
        first_party_host: &str,
        resource_type: ResourceTypeMask,
        resolver: Option<&R>,
        now_ms: u64,
    ) -> SubresourceShieldOutcome {
        self.telemetry.requests_evaluated += 1;

        let strip_outcome = self.url_stripper.strip_url_with_engine(
            request_url,
            first_party_host,
            resource_type,
            &self.filter_engine,
        );
        if strip_outcome.was_modified {
            self.telemetry.urls_cleaned += 1;
            self.telemetry.tracking_params_stripped += strip_outcome.stripped_params.len() as u64;
        }

        let sanitized_view = ParsedUrlView::parse(&strip_outcome.cleaned_url);
        let ctx = RequestContext::build(
            &sanitized_view,
            first_party_host,
            resource_type,
            self.filter_engine.public_suffix_matcher(),
        );
        let decision = self.filter_engine.evaluate_request(&ctx);

        let csp_directives = if resource_type.matches(
            ResourceTypeMask::DOCUMENT | ResourceTypeMask::SUBDOCUMENT,
            0,
        ) {
            let dirs = self.filter_engine.evaluate_csp_directives(&ctx);
            self.telemetry.csp_rules_injected += dirs.len() as u64;
            dirs
        } else {
            Vec::new()
        };

        if decision.exception {
            self.telemetry.requests_allowed_by_exception += 1;
            return SubresourceShieldOutcome {
                original_url: request_url.to_string(),
                sanitized_url: strip_outcome.cleaned_url,
                stripped_params: strip_outcome.stripped_params,
                blocked: false,
                exception: true,
                important: decision.important,
                surrogate: None,
                cname_result: None,
                matched_rule: decision.exception_rule,
                csp_directives,
            };
        }

        if decision.blocked {
            self.telemetry.requests_blocked += 1;
            let surrogate = decision
                .redirect_surrogate
                .as_deref()
                .and_then(|name| self.surrogates.resolve(name).cloned());
            if surrogate.is_some() {
                self.telemetry.surrogates_served += 1;
            }
            return SubresourceShieldOutcome {
                original_url: request_url.to_string(),
                sanitized_url: strip_outcome.cleaned_url,
                stripped_params: strip_outcome.stripped_params,
                blocked: true,
                exception: false,
                important: decision.important,
                surrogate,
                cname_result: None,
                matched_rule: decision.matched_rule,
                csp_directives,
            };
        }

        let cname_result = if let Some(res) = resolver {
            let uncloaked = self.cname_uncloaker.uncloak_request(
                &strip_outcome.cleaned_url,
                first_party_host,
                resource_type,
                res,
                Some(&self.filter_engine),
                now_ms,
            );
            if uncloaked.is_cloaked_third_party {
                self.telemetry.cname_cloaks_detected += 1;
            }
            if uncloaked.should_block {
                self.telemetry.requests_blocked += 1;
                self.telemetry.cname_cloaks_blocked += 1;
            }
            Some(uncloaked)
        } else {
            None
        };

        let cname_blocked = cname_result.as_ref().is_some_and(|c| c.should_block);
        let matched_rule = cname_result
            .as_ref()
            .and_then(|c| c.matched_filter_rule.clone().or_else(|| c.matched_tracker_suffix.clone()));

        SubresourceShieldOutcome {
            original_url: request_url.to_string(),
            sanitized_url: strip_outcome.cleaned_url,
            stripped_params: strip_outcome.stripped_params,
            blocked: cname_blocked,
            exception: false,
            important: false,
            surrogate: None,
            cname_result,
            matched_rule,
            csp_directives,
        }
    }

    /// Resolves cosmetic & procedural DOM filters for `page_url` using active document exception rules.
    pub fn cosmetic_bundle_for_page(&self, page_url: &str) -> PageCosmeticBundle {
        let parsed = ParsedUrlView::parse(page_url);
        let ctx = RequestContext::build(
            &parsed,
            &parsed.host,
            ResourceTypeMask(ResourceTypeMask::DOCUMENT),
            self.filter_engine.public_suffix_matcher(),
        );
        let doc_dec = self.filter_engine.evaluate_request(&ctx);
        self.cosmetic_engine
            .resolve_for_host(&parsed.host, doc_dec.document_exceptions)
    }

    /// Runs a bounce-tracking purge cycle and updates coordinator telemetry.
    pub fn run_bounce_purge(&mut self, now_ms: u64) -> BouncePurgeSummary {
        let summary = self.bounce_defender.execute_purge_cycle(now_ms);
        self.telemetry.bounce_sites_purged += summary.purged_sites.len() as u64;
        summary
    }
}
