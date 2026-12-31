//! Pure-Rust Web Security & Modern Fetch Primitives:
//! - FIPS 180-4 SHA-256, SHA-384, SHA-512 & Base64
//! - CHIPS Partitioned Cookies (double-keyed `(top_level_site, host)` jar, `SameSite`, `__Host-`/`__Secure-`)
//! - HSTS (RFC 6797 `Strict-Transport-Security` store + `includeSubDomains` + built-in preload set)
//! - SRI (W3C Subresource Integrity `sha256-`/`sha384-`/`sha512-` verifier)
//! - CSP3 (W3C Content Security Policy Level 3 parser, evaluator, `upgrade-insecure-requests`, violation reports)
//! - CORS (WHATWG Fetch §4.9 simple vs preflight `OPTIONS` + preflight cache) & COOP / COEP / CORP (`crossOriginIsolated`)
//! - Server-Sent Events (`EventSource`) RFC 8895 incremental chunk parser
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`), zero external dependencies.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::net::IpAddr;
use std::time::{Duration, Instant};

// ============================================================================
// Pure-Rust FIPS 180-4 SHA-256, SHA-384, SHA-512 & Base64
// ============================================================================

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const SHA512_K: [u64; 80] = [
    0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
    0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
    0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
    0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
    0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
    0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
    0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
    0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
    0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
    0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
    0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
    0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
    0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
    0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
];

/// Compute FIPS 180-4 SHA-256 digest of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for block in padded.as_chunks::<64>().0 {
        for (wi, word) in w.iter_mut().zip(block.as_chunks::<4>().0.iter()) {
            *wi = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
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
                .wrapping_add(SHA256_K[i])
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

fn sha512_core(data: &[u8], iv: [u64; 8]) -> [u64; 8] {
    let mut h = iv;
    let bit_len = (data.len() as u128).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 144);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 128) != 112 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u64; 80];
    for block in padded.as_chunks::<128>().0 {
        for (wi, word) in w.iter_mut().zip(block.as_chunks::<8>().0.iter()) {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(word);
            *wi = u64::from_be_bytes(bytes);
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA512_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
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
    h
}

/// Compute FIPS 180-4 SHA-384 digest of `data`.
pub fn sha384(data: &[u8]) -> [u8; 48] {
    let h = sha512_core(
        data,
        [
            0xcbbb9d5dc1059ed8, 0x629a292a367cd507, 0x9159015a3070dd17, 0x152fecd8f70e5939,
            0x67332667ffc00b31, 0x8eb44a8768581511, 0xdb0c2e0d64f98fa7, 0x47b5481dbefa4fa4,
        ],
    );
    let mut out = [0u8; 48];
    for (i, word) in h[..6].iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Compute FIPS 180-4 SHA-512 digest of `data`.
pub fn sha512(data: &[u8]) -> [u8; 64] {
    let h = sha512_core(
        data,
        [
            0x6a09e667f3bcc908, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1,
            0x510e527fade682d1, 0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
        ],
    );
    let mut out = [0u8; 64];
    for (i, word) in h.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&word.to_be_bytes());
    }
    out
}

const BASE64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard RFC 4648 Base64 encoding (with `=` padding).
pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = (u32::from(input[i]) << 16)
            | (u32::from(input[i + 1]) << 8)
            | u32::from(input[i + 2]);
        out.push(BASE64_STD[((n >> 18) & 0x3F) as usize] as char);
        out.push(BASE64_STD[((n >> 12) & 0x3F) as usize] as char);
        out.push(BASE64_STD[((n >> 6) & 0x3F) as usize] as char);
        out.push(BASE64_STD[(n & 0x3F) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = u32::from(input[i]) << 16;
        out.push(BASE64_STD[((n >> 18) & 0x3F) as usize] as char);
        out.push(BASE64_STD[((n >> 12) & 0x3F) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = (u32::from(input[i]) << 16) | (u32::from(input[i + 1]) << 8);
        out.push(BASE64_STD[((n >> 18) & 0x3F) as usize] as char);
        out.push(BASE64_STD[((n >> 12) & 0x3F) as usize] as char);
        out.push(BASE64_STD[((n >> 6) & 0x3F) as usize] as char);
        out.push('=');
    }
    out
}

// ============================================================================
// 1. CHIPS Partitioned Cookies (Double-Keyed `(top_level_site, host)` Jar)
// ============================================================================

/// Common two-label public suffixes for lightweight eTLD+1 site computation.
const MULTI_LABEL_PSL: &[&str] = &[
    "co.uk", "org.uk", "gov.uk", "ac.uk", "com.au", "net.au", "org.au", "co.jp", "ne.jp",
    "or.jp", "co.nz", "com.br", "com.cn", "com.mx", "co.in", "com.sg", "co.kr", "com.tw",
];

/// Compute the registrable domain (eTLD+1) for a hostname.
pub fn registrable_domain(host: &str) -> String {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.parse::<IpAddr>().is_ok() || !h.contains('.') {
        return h;
    }
    let labels: Vec<&str> = h.split('.').collect();
    if labels.len() >= 3 {
        let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
        if MULTI_LABEL_PSL.contains(&last_two.as_str()) {
            return format!("{}.{}", labels[labels.len() - 3], last_two);
        }
    }
    format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1])
}

/// Schemeful site key `(scheme, registrable_domain)` used for CHIPS partitioning and SameSite checks.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SiteKey {
    pub scheme: String,
    pub registrable_domain: String,
}

impl SiteKey {
    pub fn from_scheme_host(scheme: &str, host: &str) -> Self {
        Self {
            scheme: scheme.to_ascii_lowercase(),
            registrable_domain: registrable_domain(host),
        }
    }
}

/// SameSite attribute for cookies (RFC 6265bis).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipsSameSite {
    Strict,
    Lax,
    None,
}

/// A parsed CHIPS-aware HTTP Cookie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChipsCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub host_only: bool,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: ChipsSameSite,
    pub partitioned: bool,
    pub max_age: Option<i64>,
    pub expires_at: Option<Instant>,
}

/// Reason a `Set-Cookie` header was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CookieRejectReason {
    MalformedHeader,
    EmptyName,
    SecurePrefixViolation,
    HostPrefixViolation,
    PartitionedRequiresSecure,
    SameSiteNoneRequiresSecure,
    DomainMismatch,
    NonSecureOriginCannotSetSecure,
}

/// Request context for cookie read/write operations.
#[derive(Debug, Clone)]
pub struct CookieRequestContext {
    pub scheme: String,
    pub host: String,
    pub path: String,
    pub top_level_site: SiteKey,
    pub is_top_level_navigation: bool,
    pub is_safe_method: bool,
    pub is_http_api: bool,
}

impl CookieRequestContext {
    pub fn is_secure(&self) -> bool {
        self.scheme.eq_ignore_ascii_case("https") || self.host.eq_ignore_ascii_case("localhost")
    }

    pub fn is_same_site(&self) -> bool {
        SiteKey::from_scheme_host(&self.scheme, &self.host) == self.top_level_site
    }
}

/// CHIPS Double-Keyed Cookie Jar keyed by `(Option<top_level_site>, cookie_domain)`.
#[derive(Debug, Default)]
pub struct ChipsCookieJar {
    /// Key: `(partition_key_if_partitioned, normalized_domain)` -> list of cookies.
    store: HashMap<(Option<SiteKey>, String), Vec<ChipsCookie>>,
}

impl ChipsCookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse and store a `Set-Cookie` header value with full CHIPS, `__Host-`, `__Secure-`, and `SameSite` validation.
    pub fn set_cookie(
        &mut self,
        header: &str,
        ctx: &CookieRequestContext,
        now: Instant,
    ) -> Result<(), CookieRejectReason> {
        let mut parts = header.split(';');
        let first = parts.next().ok_or(CookieRejectReason::MalformedHeader)?;
        let (raw_name, raw_val) = first
            .split_once('=')
            .ok_or(CookieRejectReason::MalformedHeader)?;
        let name = raw_name.trim().to_string();
        let value = raw_val.trim().to_string();
        if name.is_empty() {
            return Err(CookieRejectReason::EmptyName);
        }

        let mut domain_attr: Option<String> = None;
        let mut path_attr: Option<String> = None;
        let mut secure = false;
        let mut http_only = false;
        let mut partitioned = false;
        let mut same_site = ChipsSameSite::Lax; // RFC 6265bis default
        let mut max_age: Option<i64> = None;

        for attr in parts {
            let trimmed = attr.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let kl = k.trim().to_ascii_lowercase();
                let vt = v.trim();
                match kl.as_str() {
                    "domain" => {
                        let d = vt.trim_start_matches('.').to_ascii_lowercase();
                        if !d.is_empty() {
                            domain_attr = Some(d);
                        }
                    }
                    "path" => {
                        if vt.starts_with('/') {
                            path_attr = Some(vt.to_string());
                        }
                    }
                    "max-age" => {
                        if let Ok(secs) = vt.parse::<i64>() {
                            max_age = Some(secs);
                        }
                    }
                    "samesite" => match vt.to_ascii_lowercase().as_str() {
                        "strict" => same_site = ChipsSameSite::Strict,
                        "lax" => same_site = ChipsSameSite::Lax,
                        "none" => same_site = ChipsSameSite::None,
                        _ => {}
                    },
                    _ => {}
                }
            } else {
                match trimmed.to_ascii_lowercase().as_str() {
                    "secure" => secure = true,
                    "httponly" => http_only = true,
                    "partitioned" => partitioned = true,
                    _ => {}
                }
            }
        }

        // Security invariants
        if secure && !ctx.is_secure() {
            return Err(CookieRejectReason::NonSecureOriginCannotSetSecure);
        }
        if partitioned && !secure {
            return Err(CookieRejectReason::PartitionedRequiresSecure);
        }
        if same_site == ChipsSameSite::None && !secure {
            return Err(CookieRejectReason::SameSiteNoneRequiresSecure);
        }

        // __Secure- prefix (RFC 6265bis §4.1.3.1)
        if name.starts_with("__Secure-") && (!secure || !ctx.is_secure()) {
            return Err(CookieRejectReason::SecurePrefixViolation);
        }
        // __Host- prefix (RFC 6265bis §4.1.3.2): Secure, secure origin, no Domain attr, Path=/
        if name.starts_with("__Host-")
            && (!secure
                || !ctx.is_secure()
                || domain_attr.is_some()
                || path_attr.as_deref() != Some("/"))
            {
                return Err(CookieRejectReason::HostPrefixViolation);
            }

        let norm_host = ctx.host.trim_end_matches('.').to_ascii_lowercase();
        let (domain, host_only) = match domain_attr {
            Some(d) => {
                if !domain_matches_cookie(&norm_host, &d) {
                    return Err(CookieRejectReason::DomainMismatch);
                }
                (d, false)
            }
            None => (norm_host, true),
        };

        let path = path_attr.unwrap_or_else(|| default_cookie_path(&ctx.path));
        let expires_at = max_age.map(|s| {
            if s <= 0 {
                now
            } else {
                now + Duration::from_secs(s as u64)
            }
        });

        let part_key = if partitioned {
            Some(ctx.top_level_site.clone())
        } else {
            None
        };
        let key = (part_key, domain.clone());
        let bucket = self.store.entry(key).or_default();

        // Remove existing cookie with same (name, domain, path).
        bucket.retain(|c| !(c.name == name && c.domain == domain && c.path == path));

        // Max-Age <= 0 deletes the cookie.
        if max_age.is_some_and(|s| s <= 0) {
            return Ok(());
        }

        bucket.push(ChipsCookie {
            name,
            value,
            domain,
            path,
            host_only,
            secure,
            http_only,
            same_site,
            partitioned,
            max_age,
            expires_at,
        });
        Ok(())
    }

    /// Retrieve matching cookies for `ctx` at time `now` (including both unpartitioned cookies
    /// and cookies partitioned under `ctx.top_level_site`).
    pub fn matching_cookies(&mut self, ctx: &CookieRequestContext, now: Instant) -> Vec<ChipsCookie> {
        let norm_host = ctx.host.trim_end_matches('.').to_ascii_lowercase();
        let is_secure = ctx.is_secure();
        let is_same_site = ctx.is_same_site();
        let mut results = Vec::new();

        for ((part, _), cookies) in self.store.iter_mut() {
            // Purge expired cookies lazily.
            cookies.retain(|c| c.expires_at.is_none_or(|exp| now < exp));

            if let Some(site) = part
                && site != &ctx.top_level_site {
                    continue;
                }

            for c in cookies.iter() {
                if c.secure && !is_secure {
                    continue;
                }
                if c.http_only && !ctx.is_http_api {
                    continue;
                }
                if c.host_only {
                    if norm_host != c.domain {
                        continue;
                    }
                } else if !domain_matches_cookie(&norm_host, &c.domain) {
                    continue;
                }
                if !path_matches_cookie(&ctx.path, &c.path) {
                    continue;
                }
                // SameSite enforcement
                if !is_same_site {
                    match c.same_site {
                        ChipsSameSite::Strict => continue,
                        ChipsSameSite::Lax => {
                            if !(ctx.is_top_level_navigation && ctx.is_safe_method) {
                                continue;
                            }
                        }
                        ChipsSameSite::None => {}
                    }
                }
                results.push(c.clone());
            }
        }

        // RFC 6265 §5.4: longer paths first.
        results.sort_by(|a, b| b.path.len().cmp(&a.path.len()).then(a.name.cmp(&b.name)));
        results
    }

    /// Format the `Cookie:` HTTP request header for `ctx`.
    pub fn cookie_header(&mut self, ctx: &CookieRequestContext, now: Instant) -> Option<String> {
        let cookies = self.matching_cookies(ctx, now);
        if cookies.is_empty() {
            return None;
        }
        let pairs: Vec<String> = cookies
            .into_iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        Some(pairs.join("; "))
    }
}

fn domain_matches_cookie(host: &str, domain: &str) -> bool {
    if host == domain {
        return true;
    }
    if host.parse::<IpAddr>().is_ok() {
        return false;
    }
    host.ends_with(domain)
        && host.len() > domain.len()
        && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
}

fn path_matches_cookie(req_path: &str, cookie_path: &str) -> bool {
    if req_path == cookie_path {
        return true;
    }
    if req_path.starts_with(cookie_path) {
        if cookie_path.ends_with('/') {
            return true;
        }
        return req_path.as_bytes().get(cookie_path.len()) == Some(&b'/');
    }
    false
}

fn default_cookie_path(req_path: &str) -> String {
    if !req_path.starts_with('/') {
        return "/".into();
    }
    match req_path.rfind('/') {
        Some(0) | None => "/".into(),
        Some(idx) => req_path[..idx].to_string(),
    }
}

// ============================================================================
// 2. HSTS (RFC 6797 Strict-Transport-Security + Built-in Preload Set)
// ============================================================================

/// Parsed `Strict-Transport-Security` header value (RFC 6797 §6.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HstsHeader {
    pub max_age: u64,
    pub include_subdomains: bool,
    pub preload: bool,
}

impl HstsHeader {
    pub fn parse(value: &str) -> Option<Self> {
        let mut max_age: Option<u64> = None;
        let mut include_subdomains = false;
        let mut preload = false;

        for part in value.split(';') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim().eq_ignore_ascii_case("max-age") {
                    if max_age.is_some() {
                        return None; // duplicate max-age invalid per RFC 6797 §6.1
                    }
                    let unquoted = v.trim().trim_matches('"');
                    max_age = Some(unquoted.parse::<u64>().ok()?);
                }
            } else if trimmed.eq_ignore_ascii_case("includesubdomains") {
                include_subdomains = true;
            } else if trimmed.eq_ignore_ascii_case("preload") {
                preload = true;
            }
        }

        Some(Self {
            max_age: max_age?,
            include_subdomains,
            preload,
        })
    }
}

/// Dynamic HSTS store entry.
#[derive(Debug, Clone)]
pub struct HstsEntry {
    pub expires_at: Instant,
    pub include_subdomains: bool,
}

/// Built-in HSTS preload entries `(domain, include_subdomains)`.
pub const HSTS_PRELOAD_LIST: &[(&str, bool)] = &[
    ("google.com", true),
    ("accounts.google.com", true),
    ("github.com", true),
    ("mozilla.org", true),
    ("cloudflare.com", true),
    ("wikipedia.org", true),
    ("stripe.com", true),
    ("paypal.com", true),
    ("1password.com", true),
    ("signal.org", true),
    ("proton.me", true),
    ("bankofamerica.com", true),
    ("chase.com", true),
    ("dropbox.com", true),
    ("twitter.com", true),
    ("x.com", true),
    ("facebook.com", true),
    ("apple.com", false),
    ("icloud.com", true),
    ("chromium.org", true),
    ("rust-lang.org", true),
    ("crates.io", true),
];

/// RFC 6797 HSTS Store with dynamic entries and built-in preload set.
#[derive(Debug, Clone)]
pub struct HstsStore {
    dynamic: HashMap<String, HstsEntry>,
    preload: HashMap<String, bool>,
}

impl Default for HstsStore {
    fn default() -> Self {
        Self::new()
    }
}

impl HstsStore {
    pub fn new() -> Self {
        let mut preload = HashMap::with_capacity(HSTS_PRELOAD_LIST.len());
        for &(domain, sub) in HSTS_PRELOAD_LIST {
            preload.insert(domain.to_string(), sub);
        }
        Self {
            dynamic: HashMap::new(),
            preload,
        }
    }

    /// Process a `Strict-Transport-Security` header from a response.
    /// RFC 6797 §8.1: MUST ignore headers received over non-HTTPS or for IP literals.
    pub fn process_header(
        &mut self,
        host: &str,
        is_https: bool,
        header_val: &str,
        now: Instant,
    ) -> bool {
        if !is_https {
            return false;
        }
        let norm = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if norm.is_empty() || norm.parse::<IpAddr>().is_ok() {
            return false;
        }
        let Some(parsed) = HstsHeader::parse(header_val) else {
            return false;
        };
        if parsed.max_age == 0 {
            self.dynamic.remove(&norm);
        } else {
            self.dynamic.insert(
                norm,
                HstsEntry {
                    expires_at: now + Duration::from_secs(parsed.max_age),
                    include_subdomains: parsed.include_subdomains,
                },
            );
        }
        true
    }

    /// Check whether `host` must be upgraded from `http://` to `https://` at time `now`.
    pub fn should_upgrade(&self, host: &str, now: Instant) -> bool {
        let norm = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if norm.is_empty() || norm.parse::<IpAddr>().is_ok() {
            return false;
        }

        // Exact match in dynamic store (overrides preload if present & valid).
        if let Some(entry) = self.dynamic.get(&norm)
            && now < entry.expires_at {
                return true;
            }
        if self.preload.contains_key(&norm) {
            return true;
        }

        // Walk parent domains for `includeSubDomains`.
        let mut rest = norm.as_str();
        while let Some((_, parent)) = rest.split_once('.') {
            if let Some(entry) = self.dynamic.get(parent)
                && now < entry.expires_at && entry.include_subdomains {
                    return true;
                }
            if self.preload.get(parent) == Some(&true) {
                return true;
            }
            rest = parent;
        }
        false
    }

    /// Upgrade an `http://` URL to `https://` if its host is covered by HSTS (port 80 stripped).
    pub fn upgrade_url(&self, url: &str, now: Instant) -> String {
        let Some(rest) = url.strip_prefix("http://") else {
            return url.to_string();
        };
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        let tail = &rest[authority_end..];
        let (host, port_opt) = match authority.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p)),
            _ => (authority, None),
        };
        if !self.should_upgrade(host, now) {
            return url.to_string();
        }
        match port_opt {
            Some("80") | None => format!("https://{host}{tail}"),
            Some(p) => format!("https://{host}:{p}{tail}"),
        }
    }
}

// ============================================================================
// 3. SRI (W3C Subresource Integrity)
// ============================================================================

/// Supported cryptographic hash algorithms for SRI and CSP3 hashes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SriAlgorithm {
    Sha256,
    Sha384,
    Sha512,
}

impl SriAlgorithm {
    pub fn from_prefix(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "sha256" => Some(Self::Sha256),
            "sha384" => Some(Self::Sha384),
            "sha512" => Some(Self::Sha512),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
        }
    }

    /// Compute the Base64-encoded digest of `payload`.
    pub fn digest_base64(self, payload: &[u8]) -> String {
        match self {
            Self::Sha256 => base64_encode(&sha256(payload)),
            Self::Sha384 => base64_encode(&sha384(payload)),
            Self::Sha512 => base64_encode(&sha512(payload)),
        }
    }
}

/// A single parsed SRI hash expression (`<alg>-<base64>[?<options>]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SriHashExpression {
    pub algorithm: SriAlgorithm,
    pub digest_base64: String,
    pub options: Option<String>,
}

/// Result of W3C Subresource Integrity verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SriResult {
    /// No valid/supported hash metadata was present (W3C SRI §3.3.5: allow fetch).
    NoValidMetadata,
    /// Payload matched a hash in the strongest algorithm tier.
    Verified {
        algorithm: SriAlgorithm,
        matched_digest: String,
    },
    /// Payload failed to match any hash in the strongest algorithm tier.
    Mismatch {
        strongest_algorithm: SriAlgorithm,
        computed_digest: String,
    },
}

/// Compute an SRI attribute value like `"sha384-<base64>"`.
pub fn compute_sri_hash(alg: SriAlgorithm, payload: &[u8]) -> String {
    format!("{}-{}", alg.as_str(), alg.digest_base64(payload))
}

/// Parse an HTML `integrity="..."` attribute into supported hash expressions.
pub fn parse_sri_metadata(integrity_attr: &str) -> Vec<SriHashExpression> {
    let mut out = Vec::new();
    for token in integrity_attr.split_ascii_whitespace() {
        let (hash_part, options) = match token.split_once('?') {
            Some((h, o)) => (h, Some(o.to_string())),
            None => (token, None),
        };
        let Some((alg_str, digest)) = hash_part.split_once('-') else {
            continue;
        };
        let Some(algorithm) = SriAlgorithm::from_prefix(alg_str) else {
            continue;
        };
        if digest.is_empty() {
            continue;
        }
        out.push(SriHashExpression {
            algorithm,
            digest_base64: digest.to_string(),
            options,
        });
    }
    out
}

/// Verify `payload` against an HTML `integrity` attribute per W3C SRI §3.3.
/// Only hashes matching the strongest present algorithm are evaluated.
pub fn verify_sri(integrity_attr: &str, payload: &[u8]) -> SriResult {
    let parsed = parse_sri_metadata(integrity_attr);
    let Some(strongest) = parsed.iter().map(|e| e.algorithm).max() else {
        return SriResult::NoValidMetadata;
    };

    let computed = strongest.digest_base64(payload);
    for expr in parsed.iter().filter(|e| e.algorithm == strongest) {
        if expr.digest_base64 == computed {
            return SriResult::Verified {
                algorithm: strongest,
                matched_digest: computed,
            };
        }
    }

    SriResult::Mismatch {
        strongest_algorithm: strongest,
        computed_digest: computed,
    }
}

// ============================================================================
// 4. CSP3 (W3C Content Security Policy Level 3 Parser & Evaluator)
// ============================================================================

/// CSP3 Directive Names (Fetch, Document, Navigation, Reporting, Upgrade).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CspDirectiveName {
    DefaultSrc,
    ScriptSrc,
    ScriptSrcElem,
    ScriptSrcAttr,
    StyleSrc,
    StyleSrcElem,
    StyleSrcAttr,
    ImgSrc,
    ConnectSrc,
    FontSrc,
    ObjectSrc,
    MediaSrc,
    FrameSrc,
    ChildSrc,
    WorkerSrc,
    ManifestSrc,
    BaseUri,
    Sandbox,
    FormAction,
    FrameAncestors,
    ReportUri,
    ReportTo,
    UpgradeInsecureRequests,
    BlockAllMixedContent,
    Other(String),
}

impl CspDirectiveName {
    pub fn parse(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "default-src" => Self::DefaultSrc,
            "script-src" => Self::ScriptSrc,
            "script-src-elem" => Self::ScriptSrcElem,
            "script-src-attr" => Self::ScriptSrcAttr,
            "style-src" => Self::StyleSrc,
            "style-src-elem" => Self::StyleSrcElem,
            "style-src-attr" => Self::StyleSrcAttr,
            "img-src" => Self::ImgSrc,
            "connect-src" => Self::ConnectSrc,
            "font-src" => Self::FontSrc,
            "object-src" => Self::ObjectSrc,
            "media-src" => Self::MediaSrc,
            "frame-src" => Self::FrameSrc,
            "child-src" => Self::ChildSrc,
            "worker-src" => Self::WorkerSrc,
            "manifest-src" => Self::ManifestSrc,
            "base-uri" => Self::BaseUri,
            "sandbox" => Self::Sandbox,
            "form-action" => Self::FormAction,
            "frame-ancestors" => Self::FrameAncestors,
            "report-uri" => Self::ReportUri,
            "report-to" => Self::ReportTo,
            "upgrade-insecure-requests" => Self::UpgradeInsecureRequests,
            "block-all-mixed-content" => Self::BlockAllMixedContent,
            other => Self::Other(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::DefaultSrc => "default-src",
            Self::ScriptSrc => "script-src",
            Self::ScriptSrcElem => "script-src-elem",
            Self::ScriptSrcAttr => "script-src-attr",
            Self::StyleSrc => "style-src",
            Self::StyleSrcElem => "style-src-elem",
            Self::StyleSrcAttr => "style-src-attr",
            Self::ImgSrc => "img-src",
            Self::ConnectSrc => "connect-src",
            Self::FontSrc => "font-src",
            Self::ObjectSrc => "object-src",
            Self::MediaSrc => "media-src",
            Self::FrameSrc => "frame-src",
            Self::ChildSrc => "child-src",
            Self::WorkerSrc => "worker-src",
            Self::ManifestSrc => "manifest-src",
            Self::BaseUri => "base-uri",
            Self::Sandbox => "sandbox",
            Self::FormAction => "form-action",
            Self::FrameAncestors => "frame-ancestors",
            Self::ReportUri => "report-uri",
            Self::ReportTo => "report-to",
            Self::UpgradeInsecureRequests => "upgrade-insecure-requests",
            Self::BlockAllMixedContent => "block-all-mixed-content",
            Self::Other(s) => s.as_str(),
        }
    }

    /// CSP3 directive fallback chain (W3C CSP3 §6.1).
    pub fn fallback_chain(&self) -> Vec<CspDirectiveName> {
        match self {
            Self::ScriptSrcElem | Self::ScriptSrcAttr => {
                vec![self.clone(), Self::ScriptSrc, Self::DefaultSrc]
            }
            Self::StyleSrcElem | Self::StyleSrcAttr => {
                vec![self.clone(), Self::StyleSrc, Self::DefaultSrc]
            }
            Self::WorkerSrc => vec![
                Self::WorkerSrc,
                Self::ChildSrc,
                Self::ScriptSrc,
                Self::DefaultSrc,
            ],
            Self::FrameSrc => vec![Self::FrameSrc, Self::ChildSrc, Self::DefaultSrc],
            Self::ScriptSrc
            | Self::StyleSrc
            | Self::ImgSrc
            | Self::ConnectSrc
            | Self::FontSrc
            | Self::ObjectSrc
            | Self::MediaSrc
            | Self::ChildSrc
            | Self::ManifestSrc => vec![self.clone(), Self::DefaultSrc],
            _ => vec![self.clone()],
        }
    }
}

/// Parsed CSP3 source expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CspSourceExpr {
    None,
    SelfOrigin,
    UnsafeInline,
    UnsafeEval,
    UnsafeHashes,
    StrictDynamic,
    ReportSample,
    WasmUnsafeEval,
    Wildcard,
    Nonce(String),
    Hash {
        algorithm: SriAlgorithm,
        digest: String,
    },
    Scheme(String),
    Host {
        scheme: Option<String>,
        host: String,
        port: Option<String>,
        path: Option<String>,
    },
}

impl CspSourceExpr {
    pub fn parse(token: &str) -> Self {
        let lower = token.to_ascii_lowercase();
        match lower.as_str() {
            "'none'" => return Self::None,
            "'self'" => return Self::SelfOrigin,
            "'unsafe-inline'" => return Self::UnsafeInline,
            "'unsafe-eval'" => return Self::UnsafeEval,
            "'unsafe-hashes'" => return Self::UnsafeHashes,
            "'strict-dynamic'" => return Self::StrictDynamic,
            "'report-sample'" => return Self::ReportSample,
            "'wasm-unsafe-eval'" => return Self::WasmUnsafeEval,
            "*" => return Self::Wildcard,
            _ => {}
        }

        // 'nonce-<base64>' (case-sensitive payload!)
        if token.len() > 8
            && token.as_bytes()[..7].eq_ignore_ascii_case(b"'nonce-")
            && token.ends_with('\'')
        {
            return Self::Nonce(token[7..token.len() - 1].to_string());
        }

        // 'sha256-...' / 'sha384-...' / 'sha512-...'
        if token.starts_with('\'') && token.ends_with('\'') && token.len() > 9 {
            let inner = &token[1..token.len() - 1];
            if let Some((alg_s, digest)) = inner.split_once('-')
                && let Some(algorithm) = SriAlgorithm::from_prefix(alg_s) {
                    return Self::Hash {
                        algorithm,
                        digest: digest.to_string(),
                    };
                }
        }

        // Scheme source: `https:`, `data:`, `blob:`, `wss:`
        if token.ends_with(':') && !token.contains('/') {
            return Self::Scheme(token[..token.len() - 1].to_ascii_lowercase());
        }

        // Host source: `[scheme://]host[:port][/path]`
        let (scheme, rest) = match token.split_once("://") {
            Some((s, r)) => (Some(s.to_ascii_lowercase()), r),
            None => (None, token),
        };
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], Some(rest[idx..].to_string())),
            None => (rest, None),
        };
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) if p == "*" || p.chars().all(|c| c.is_ascii_digit()) => {
                (h.to_ascii_lowercase(), Some(p.to_string()))
            }
            _ => (authority.to_ascii_lowercase(), None),
        };
        Self::Host {
            scheme,
            host,
            port,
            path,
        }
    }
}

/// Parsed URL components used by CSP3 and CORS evaluators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrlParts {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl ParsedUrlParts {
    pub fn parse(url: &str) -> Option<Self> {
        let (scheme_raw, rest) = url.split_once(':')?;
        let scheme = scheme_raw.to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "http" | "ws" => 80,
            "https" | "wss" => 443,
            _ => 0,
        };
        if let Some(after_slashes) = rest.strip_prefix("//") {
            let auth_end = after_slashes
                .find(['/', '?', '#'])
                .unwrap_or(after_slashes.len());
            let authority = &after_slashes[..auth_end];
            let path_part = &after_slashes[auth_end..];
            let path_end = path_part.find(['?', '#']).unwrap_or(path_part.len());
            let path = if path_end == 0 {
                "/".to_string()
            } else {
                path_part[..path_end].to_string()
            };
            let (host, port) = match authority.rsplit_once(':') {
                Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
                    (h.to_ascii_lowercase(), p.parse::<u16>().ok()?)
                }
                _ => (authority.to_ascii_lowercase(), default_port),
            };
            Some(Self {
                scheme,
                host,
                port,
                path,
            })
        } else {
            // Non-hierarchical schemes like `data:`, `blob:`
            Some(Self {
                scheme,
                host: String::new(),
                port: 0,
                path: rest.to_string(),
            })
        }
    }

    pub fn origin_string(&self) -> String {
        let is_default = (self.scheme == "http" && self.port == 80)
            || (self.scheme == "https" && self.port == 443);
        if is_default || self.port == 0 {
            format!("{}://{}", self.scheme, self.host)
        } else {
            format!("{}://{}:{}", self.scheme, self.host, self.port)
        }
    }
}

/// CSP3 enforcement disposition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CspDisposition {
    Enforce,
    ReportOnly,
}

/// Structured CSP3 Violation Report (W3C CSP3 §5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CspViolationReport {
    pub document_uri: String,
    pub blocked_uri: String,
    pub violated_directive: String,
    pub effective_directive: String,
    pub original_policy: String,
    pub disposition: CspDisposition,
}

impl CspViolationReport {
    /// Serialize the violation report as a standard `application/csp-report` JSON object.
    pub fn to_json(&self) -> String {
        let disp = match self.disposition {
            CspDisposition::Enforce => "enforce",
            CspDisposition::ReportOnly => "report",
        };
        format!(
            "{{\"csp-report\":{{\"document-uri\":\"{}\",\"blocked-uri\":\"{}\",\"violated-directive\":\"{}\",\"effective-directive\":\"{}\",\"original-policy\":\"{}\",\"disposition\":\"{}\"}}}}",
            escape_json(&self.document_uri),
            escape_json(&self.blocked_uri),
            escape_json(&self.violated_directive),
            escape_json(&self.effective_directive),
            escape_json(&self.original_policy),
            disp,
        )
    }
}

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// A single parsed Content Security Policy Level 3 policy.
#[derive(Debug, Clone)]
pub struct CspPolicy3 {
    pub raw: String,
    pub disposition: CspDisposition,
    pub directives: HashMap<CspDirectiveName, Vec<CspSourceExpr>>,
    pub report_uris: Vec<String>,
    pub report_to: Option<String>,
    pub upgrade_insecure_requests: bool,
    pub block_all_mixed_content: bool,
}

impl CspPolicy3 {
    /// Parse a single CSP3 policy header value (first duplicate directive wins per CSP3 §2.2.1).
    pub fn parse(header: &str, disposition: CspDisposition) -> Self {
        let mut directives = HashMap::new();
        let mut report_uris = Vec::new();
        let mut report_to = None;
        let mut upgrade_insecure_requests = false;
        let mut block_all_mixed_content = false;

        for raw_dir in header.split(';') {
            let trimmed = raw_dir.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut tokens = trimmed.split_ascii_whitespace();
            let Some(name_str) = tokens.next() else {
                continue;
            };
            let dir_name = CspDirectiveName::parse(name_str);

            match &dir_name {
                CspDirectiveName::UpgradeInsecureRequests => {
                    upgrade_insecure_requests = true;
                    continue;
                }
                CspDirectiveName::BlockAllMixedContent => {
                    block_all_mixed_content = true;
                    continue;
                }
                CspDirectiveName::ReportUri => {
                    if report_uris.is_empty() {
                        report_uris.extend(tokens.map(|t| t.to_string()));
                    }
                    continue;
                }
                CspDirectiveName::ReportTo => {
                    if report_to.is_none() {
                        report_to = tokens.next().map(|t| t.to_string());
                    }
                    continue;
                }
                _ => {}
            }

            // CSP3 §2.2.1: ignore duplicate directive names (first wins).
            if directives.contains_key(&dir_name) {
                continue;
            }
            let exprs: Vec<CspSourceExpr> = tokens.map(CspSourceExpr::parse).collect();
            directives.insert(dir_name, exprs);
        }

        Self {
            raw: header.to_string(),
            disposition,
            directives,
            report_uris,
            report_to,
            upgrade_insecure_requests,
            block_all_mixed_content,
        }
    }

    /// Resolve the active directive and its source list using the CSP3 fallback chain.
    pub fn effective_directive(
        &self,
        requested: &CspDirectiveName,
    ) -> Option<(CspDirectiveName, &[CspSourceExpr])> {
        for cand in requested.fallback_chain() {
            if let Some(list) = self.directives.get(&cand) {
                return Some((cand, list.as_slice()));
            }
        }
        None
    }

    /// Upgrade an `http://` URL to `https://` if `upgrade-insecure-requests` is active.
    pub fn maybe_upgrade_url(&self, url: &str) -> String {
        if self.upgrade_insecure_requests
            && let Some(rest) = url.strip_prefix("http://") {
                return format!("https://{rest}");
            }
        url.to_string()
    }

    /// Evaluate whether a network resource load from `target_url` is allowed under `directive`.
    /// For scripts, pass optional `nonce` and `is_parser_inserted` (for `'strict-dynamic'`).
    pub fn check_url(
        &self,
        directive: &CspDirectiveName,
        document_url: &str,
        target_url: &str,
        nonce: Option<&str>,
        is_parser_inserted: bool,
    ) -> Result<(), Box<CspViolationReport>> {
        let Some((violated_dir, exprs)) = self.effective_directive(directive) else {
            return Ok(());
        };

        let doc = ParsedUrlParts::parse(document_url);
        let target = ParsedUrlParts::parse(target_url);

        if exprs.contains(&CspSourceExpr::None) {
            return Err(Box::new(self.make_report(document_url, target_url, &violated_dir, directive)));
        }

        // Check nonce first (overrides 'strict-dynamic' and host lists).
        if let Some(n) = nonce
            && !n.is_empty()
                && exprs
                    .iter()
                    .any(|e| matches!(e, CspSourceExpr::Nonce(en) if en == n))
            {
                return Ok(());
            }

        // CSP3 §6.6.1: If `'strict-dynamic'` is present in a script directive:
        // - Non-parser-inserted scripts (dynamically created by already-trusted script) are allowed.
        // - Host/scheme/'self'/'unsafe-inline' expressions are IGNORED.
        let is_script_dir = matches!(
            directive,
            CspDirectiveName::ScriptSrc
                | CspDirectiveName::ScriptSrcElem
                | CspDirectiveName::WorkerSrc
        );
        if is_script_dir && exprs.contains(&CspSourceExpr::StrictDynamic) {
            if !is_parser_inserted {
                return Ok(());
            }
            return Err(Box::new(self.make_report(document_url, target_url, &violated_dir, directive)));
        }

        if let (Some(doc_u), Some(tgt_u)) = (doc.as_ref(), target.as_ref()) {
            for expr in exprs {
                if source_expr_matches_url(expr, doc_u, tgt_u) {
                    return Ok(());
                }
            }
        }

        Err(Box::new(self.make_report(document_url, target_url, &violated_dir, directive)))
    }

    /// Evaluate whether an inline script or style (`content`, optional `nonce`) is allowed.
    pub fn check_inline(
        &self,
        directive: &CspDirectiveName,
        document_url: &str,
        content: &str,
        nonce: Option<&str>,
    ) -> Result<(), Box<CspViolationReport>> {
        let Some((violated_dir, exprs)) = self.effective_directive(directive) else {
            return Ok(());
        };

        if exprs.contains(&CspSourceExpr::None) {
            return Err(Box::new(self.make_report(document_url, "inline", &violated_dir, directive)));
        }

        // 1. Nonce match
        if let Some(n) = nonce
            && !n.is_empty()
                && exprs
                    .iter()
                    .any(|e| matches!(e, CspSourceExpr::Nonce(en) if en == n))
            {
                return Ok(());
            }

        // 2. Hash match ('sha256-...', 'sha384-...', 'sha512-...')
        let bytes = content.as_bytes();
        for expr in exprs {
            if let CspSourceExpr::Hash { algorithm, digest } = expr
                && algorithm.digest_base64(bytes) == *digest {
                    return Ok(());
                }
        }

        // 3. 'unsafe-inline' is ONLY effective if NO nonce, hash, or 'strict-dynamic' is present (CSP3 §4.2.2).
        let has_nonce_or_hash_or_strict = exprs.iter().any(|e| {
            matches!(
                e,
                CspSourceExpr::Nonce(_)
                    | CspSourceExpr::Hash { .. }
                    | CspSourceExpr::StrictDynamic
            )
        });
        if !has_nonce_or_hash_or_strict && exprs.contains(&CspSourceExpr::UnsafeInline) {
            return Ok(());
        }

        Err(Box::new(self.make_report(document_url, "inline", &violated_dir, directive)))
    }

    fn make_report(
        &self,
        document_url: &str,
        blocked_uri: &str,
        violated: &CspDirectiveName,
        effective: &CspDirectiveName,
    ) -> CspViolationReport {
        CspViolationReport {
            document_uri: document_url.to_string(),
            blocked_uri: blocked_uri.to_string(),
            violated_directive: violated.as_str().to_string(),
            effective_directive: effective.as_str().to_string(),
            original_policy: self.raw.clone(),
            disposition: self.disposition,
        }
    }
}

fn source_expr_matches_url(
    expr: &CspSourceExpr,
    doc: &ParsedUrlParts,
    target: &ParsedUrlParts,
) -> bool {
    match expr {
        CspSourceExpr::Wildcard => {
            // CSP3 §6.7.2.4: `*` matches network schemes (http, https, ws, wss), not data:/blob:/javascript:.
            matches!(target.scheme.as_str(), "http" | "https" | "ws" | "wss")
        }
        CspSourceExpr::SelfOrigin => {
            target.host == doc.host
                && target.port == doc.port
                && (target.scheme == doc.scheme
                    || (doc.scheme == "http" && target.scheme == "https"))
        }
        CspSourceExpr::Scheme(s) => target.scheme == *s,
        CspSourceExpr::Host {
            scheme,
            host,
            port,
            path,
        } => {
            if let Some(req_scheme) = scheme {
                if &target.scheme != req_scheme {
                    return false;
                }
            } else if target.scheme != doc.scheme
                && !(doc.scheme == "http" && target.scheme == "https")
            {
                return false;
            }

            let host_ok = if host == "*" {
                true
            } else if let Some(suffix) = host.strip_prefix("*.") {
                target.host.ends_with(suffix)
                    && target.host.len() > suffix.len()
                    && target.host.as_bytes()[target.host.len() - suffix.len() - 1] == b'.'
            } else {
                target.host == *host
            };
            if !host_ok {
                return false;
            }

            if let Some(p) = port
                && p != "*" && p.parse::<u16>().ok() != Some(target.port) {
                    return false;
                }

            if let Some(req_path) = path {
                if req_path.ends_with('/') {
                    if !target.path.starts_with(req_path.as_str()) {
                        return false;
                    }
                } else if target.path != *req_path {
                    return false;
                }
            }

            true
        }
        _ => false,
    }
}

// ============================================================================
// 5. CORS (WHATWG Fetch §4.9) + COOP / COEP / CORP (`crossOriginIsolated`)
// ============================================================================

/// Fetch credentials mode for CORS checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CredentialsMode {
    Omit,
    SameOrigin,
    Include,
}

/// Outgoing CORS request descriptor.
#[derive(Debug, Clone)]
pub struct CorsRequest {
    pub origin: String,
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub credentials: CredentialsMode,
}

/// Parsed CORS response headers.
#[derive(Debug, Clone, Default)]
pub struct CorsResponseHeaders {
    pub allow_origin: Option<String>,
    pub allow_credentials: bool,
    pub allow_methods: Vec<String>,
    pub allow_headers: Vec<String>,
    pub expose_headers: Vec<String>,
    pub max_age_secs: Option<u64>,
}

impl CorsResponseHeaders {
    pub fn from_headers(headers: &[(String, String)]) -> Self {
        let mut out = Self::default();
        for (k, v) in headers {
            match k.to_ascii_lowercase().as_str() {
                "access-control-allow-origin" => out.allow_origin = Some(v.trim().to_string()),
                "access-control-allow-credentials" => {
                    out.allow_credentials = v.trim() == "true";
                }
                "access-control-allow-methods" => {
                    out.allow_methods.extend(
                        v.split(',')
                            .map(|s| s.trim().to_ascii_uppercase())
                            .filter(|s| !s.is_empty()),
                    );
                }
                "access-control-allow-headers" => {
                    out.allow_headers.extend(
                        v.split(',')
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| !s.is_empty()),
                    );
                }
                "access-control-expose-headers" => {
                    out.expose_headers.extend(
                        v.split(',')
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| !s.is_empty()),
                    );
                }
                "access-control-max-age" => {
                    if let Ok(secs) = v.trim().parse::<u64>() {
                        out.max_age_secs = Some(secs.min(7200)); // capped at 2 hours per Chromium/Fetch
                    }
                }
                _ => {}
            }
        }
        out
    }
}

/// Preflight `OPTIONS` request generated by the CORS evaluator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorsPreflightRequest {
    pub url: String,
    pub origin: String,
    pub access_control_request_method: String,
    pub access_control_request_headers: Vec<String>,
}

/// CORS decision / failure reasons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CorsError {
    MissingAllowOrigin,
    OriginMismatch { expected: String, actual: String },
    WildcardWithCredentials,
    CredentialsNotAllowed,
    MethodNotAllowed(String),
    HeaderNotAllowed(String),
}

/// Check if an HTTP method is CORS-safelisted (Fetch §2.2.1: GET, HEAD, POST).
pub fn is_cors_safelisted_method(method: &str) -> bool {
    matches!(
        method.to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "POST"
    )
}

/// Check if a request header `(name, value)` is CORS-safelisted (Fetch §2.2.2).
pub fn is_cors_safelisted_request_header(name: &str, value: &str) -> bool {
    if value.len() > 128 {
        return false;
    }
    match name.to_ascii_lowercase().as_str() {
        "accept" | "accept-language" | "content-language" => true,
        "content-type" => {
            let mime = value.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            matches!(
                mime.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            )
        }
        _ => false,
    }
}

/// Determine whether a CORS request requires a preflight `OPTIONS` exchange.
pub fn cors_needs_preflight(req: &CorsRequest) -> bool {
    if !is_cors_safelisted_method(&req.method) {
        return true;
    }
    req.headers
        .iter()
        .any(|(k, v)| !is_cors_safelisted_request_header(k, v))
}

#[derive(Debug, Clone)]
struct PreflightCacheEntry {
    allowed_methods: HashSet<String>,
    allowed_headers: HashSet<String>,
    wildcard_methods: bool,
    wildcard_headers: bool,
    expires_at: Instant,
}

/// CORS Evaluator with WHATWG Fetch §4.9.1 preflight cache.
#[derive(Debug, Default)]
pub struct CorsEvaluator {
    /// Keyed by `(origin, url, credentials_include)`.
    preflight_cache: HashMap<(String, String, bool), PreflightCacheEntry>,
}

impl CorsEvaluator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a preflight `OPTIONS` request if needed and not already satisfied by cache.
    pub fn prepare_preflight(
        &mut self,
        req: &CorsRequest,
        now: Instant,
    ) -> Option<CorsPreflightRequest> {
        if !cors_needs_preflight(req) {
            return None;
        }
        let non_safelisted_headers: Vec<String> = {
            let mut hs: Vec<String> = req
                .headers
                .iter()
                .filter(|(k, v)| !is_cors_safelisted_request_header(k, v))
                .map(|(k, _)| k.to_ascii_lowercase())
                .collect();
            hs.sort();
            hs.dedup();
            hs
        };

        let key = (
            req.origin.clone(),
            req.url.clone(),
            req.credentials == CredentialsMode::Include,
        );
        if let Some(entry) = self.preflight_cache.get(&key)
            && now < entry.expires_at {
                let method_upper = req.method.to_ascii_uppercase();
                let method_ok = is_cors_safelisted_method(&method_upper)
                    || entry.wildcard_methods
                    || entry.allowed_methods.contains(&method_upper);
                let headers_ok = non_safelisted_headers.iter().all(|h| {
                    entry.wildcard_headers || entry.allowed_headers.contains(h)
                });
                if method_ok && headers_ok {
                    return None;
                }
            }

        Some(CorsPreflightRequest {
            url: req.url.clone(),
            origin: req.origin.clone(),
            access_control_request_method: req.method.to_ascii_uppercase(),
            access_control_request_headers: non_safelisted_headers,
        })
    }

    /// Validate a preflight `OPTIONS` response and populate the preflight cache.
    pub fn validate_preflight(
        &mut self,
        req: &CorsRequest,
        resp: &CorsResponseHeaders,
        now: Instant,
    ) -> Result<(), CorsError> {
        self.validate_origin_and_credentials(req, resp)?;

        let creds = req.credentials == CredentialsMode::Include;
        let method_upper = req.method.to_ascii_uppercase();
        let wildcard_methods = !creds && resp.allow_methods.iter().any(|m| m == "*");
        if !is_cors_safelisted_method(&method_upper)
            && !wildcard_methods
            && !resp.allow_methods.iter().any(|m| m == &method_upper)
        {
            return Err(CorsError::MethodNotAllowed(method_upper));
        }

        let wildcard_headers = !creds && resp.allow_headers.iter().any(|h| h == "*");
        for (k, v) in &req.headers {
            if is_cors_safelisted_request_header(k, v) {
                continue;
            }
            let kl = k.to_ascii_lowercase();
            // `authorization` is never matched by `*` per Fetch §4.9.
            let matched_wildcard = wildcard_headers && kl != "authorization";
            if !matched_wildcard && !resp.allow_headers.iter().any(|h| h == &kl) {
                return Err(CorsError::HeaderNotAllowed(kl));
            }
        }

        if let Some(max_age) = resp.max_age_secs
            && max_age > 0 {
                let key = (req.origin.clone(), req.url.clone(), creds);
                self.preflight_cache.insert(
                    key,
                    PreflightCacheEntry {
                        allowed_methods: resp.allow_methods.iter().cloned().collect(),
                        allowed_headers: resp.allow_headers.iter().cloned().collect(),
                        wildcard_methods,
                        wildcard_headers,
                        expires_at: now + Duration::from_secs(max_age),
                    },
                );
            }

        Ok(())
    }

    /// Validate an actual CORS response and return the list of response header names exposed to JS.
    pub fn validate_actual_response(
        &self,
        req: &CorsRequest,
        resp: &CorsResponseHeaders,
        response_headers: &[(String, String)],
    ) -> Result<Vec<(String, String)>, CorsError> {
        self.validate_origin_and_credentials(req, resp)?;
        let creds = req.credentials == CredentialsMode::Include;
        let expose_all = !creds && resp.expose_headers.iter().any(|h| h == "*");

        let exposed = response_headers
            .iter()
            .filter(|(k, _)| {
                let kl = k.to_ascii_lowercase();
                if matches!(
                    kl.as_str(),
                    "cache-control"
                        | "content-language"
                        | "content-length"
                        | "content-type"
                        | "expires"
                        | "last-modified"
                        | "pragma"
                ) {
                    return true;
                }
                if kl == "set-cookie" || kl == "set-cookie2" {
                    return false;
                }
                expose_all || resp.expose_headers.iter().any(|e| e == &kl)
            })
            .cloned()
            .collect();

        Ok(exposed)
    }

    fn validate_origin_and_credentials(
        &self,
        req: &CorsRequest,
        resp: &CorsResponseHeaders,
    ) -> Result<(), CorsError> {
        let Some(acao) = &resp.allow_origin else {
            return Err(CorsError::MissingAllowOrigin);
        };
        let creds = req.credentials == CredentialsMode::Include;
        if acao == "*" {
            if creds {
                return Err(CorsError::WildcardWithCredentials);
            }
            return Ok(());
        }
        if acao != &req.origin {
            return Err(CorsError::OriginMismatch {
                expected: req.origin.clone(),
                actual: acao.clone(),
            });
        }
        if creds && !resp.allow_credentials {
            return Err(CorsError::CredentialsNotAllowed);
        }
        Ok(())
    }
}

/// Cross-Origin-Opener-Policy (COOP) header values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoopPolicy {
    UnsafeNone,
    SameOriginAllowPopups,
    SameOrigin,
    SameOriginPlusCoep,
}

impl CoopPolicy {
    pub fn parse(header: &str) -> Self {
        match header.split(';').next().unwrap_or("").trim().to_ascii_lowercase().as_str() {
            "same-origin" => Self::SameOrigin,
            "same-origin-allow-popups" => Self::SameOriginAllowPopups,
            "same-origin-plus-coep" => Self::SameOriginPlusCoep,
            _ => Self::UnsafeNone,
        }
    }
}

/// Cross-Origin-Embedder-Policy (COEP) header values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoepPolicy {
    UnsafeNone,
    RequireCorp,
    Credentialless,
}

impl CoepPolicy {
    pub fn parse(header: &str) -> Self {
        match header.split(';').next().unwrap_or("").trim().to_ascii_lowercase().as_str() {
            "require-corp" => Self::RequireCorp,
            "credentialless" => Self::Credentialless,
            _ => Self::UnsafeNone,
        }
    }
}

/// Cross-Origin-Resource-Policy (CORP) header values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorpPolicy {
    SameOrigin,
    SameSite,
    CrossOrigin,
}

impl CorpPolicy {
    pub fn parse(header: &str) -> Option<Self> {
        match header.trim().to_ascii_lowercase().as_str() {
            "same-origin" => Some(Self::SameOrigin),
            "same-site" => Some(Self::SameSite),
            "cross-origin" => Some(Self::CrossOrigin),
            _ => None,
        }
    }
}

/// Evaluate `window.crossOriginIsolated` (HTML Standard §7.2):
/// True iff COOP is `same-origin` (or `same-origin-plus-coep`) AND COEP is `require-corp` or `credentialless`.
pub fn is_cross_origin_isolated(coop: CoopPolicy, coep: CoepPolicy) -> bool {
    let coop_ok = matches!(coop, CoopPolicy::SameOrigin | CoopPolicy::SameOriginPlusCoep);
    let coep_ok = matches!(coep, CoepPolicy::RequireCorp | CoepPolicy::Credentialless);
    coop_ok && coep_ok
}

/// Evaluate whether a subresource from `resource_url` with `resource_corp` can be embedded by
/// `requester_url` operating under `requester_coep` (Fetch §4.10).
pub fn check_corp_access(
    requester_url: &str,
    resource_url: &str,
    resource_corp: Option<CorpPolicy>,
    requester_coep: CoepPolicy,
    is_cors_mode: bool,
) -> bool {
    let (Some(req), Some(res)) = (
        ParsedUrlParts::parse(requester_url),
        ParsedUrlParts::parse(resource_url),
    ) else {
        return false;
    };

    let same_origin = req.scheme == res.scheme && req.host == res.host && req.port == res.port;
    let same_site = SiteKey::from_scheme_host(&req.scheme, &req.host)
        == SiteKey::from_scheme_host(&res.scheme, &res.host);

    // Effective CORP when COEP is require-corp defaults to SameOrigin for no-cors requests.
    let effective_corp = match resource_corp {
        Some(c) => Some(c),
        None if requester_coep == CoepPolicy::RequireCorp && !is_cors_mode => {
            Some(CorpPolicy::SameOrigin)
        }
        None => None,
    };

    match effective_corp {
        None | Some(CorpPolicy::CrossOrigin) => true,
        Some(CorpPolicy::SameSite) => same_site,
        Some(CorpPolicy::SameOrigin) => same_origin,
    }
}

// ============================================================================
// 6. Server-Sent Events (`EventSource`) RFC 8895 / WHATWG HTML §9.2 Parser
// ============================================================================

/// A dispatched Server-Sent Event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event_type: String,
    pub data: String,
    pub last_event_id: String,
}

/// Connection lifecycle state of an `EventSource` client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventSourceState {
    Connecting,
    Open,
    Closed,
}

/// Incremental streaming parser for `text/event-stream` (RFC 8895 / WHATWG HTML §9.2).
///
/// Correctly handles:
/// - UTF-8 BOM (`\u{FEFF}`) stripping at stream start
/// - `\r\n`, `\n`, and `\r` line endings, including `\r` / `\n` split across chunk boundaries
/// - `data:`, `event:`, `id:` (ignoring values containing U+0000), `retry:` (ASCII digits only)
/// - Comments (`:...`) and single optional leading space removal after `:`
/// - Persistent `last_event_id` and `reconnection_time_ms` across events & reconnects
#[derive(Debug, Clone)]
pub struct SseParser {
    line_buf: Vec<u8>,
    saw_first_chunk: bool,
    pending_cr: bool,
    data_buf: String,
    has_data: bool,
    event_type_buf: String,
    last_event_id: String,
    reconnection_time_ms: u64,
    state: EventSourceState,
}

impl Default for SseParser {
    fn default() -> Self {
        Self::new()
    }
}

impl SseParser {
    pub fn new() -> Self {
        Self {
            line_buf: Vec::new(),
            saw_first_chunk: false,
            pending_cr: false,
            data_buf: String::new(),
            has_data: false,
            event_type_buf: String::new(),
            last_event_id: String::new(),
            reconnection_time_ms: 3_000, // default 3s reconnect interval
            state: EventSourceState::Open,
        }
    }

    pub fn last_event_id(&self) -> &str {
        &self.last_event_id
    }

    pub fn reconnection_time_ms(&self) -> u64 {
        self.reconnection_time_ms
    }

    pub fn state(&self) -> EventSourceState {
        self.state
    }

    pub fn close(&mut self) {
        self.state = EventSourceState::Closed;
    }

    /// Starts a new response body (a reconnect): drops any half-read line or event, keeps
    /// the last event ID and the reconnection time.
    pub fn reset_stream(&mut self) {
        self.line_buf.clear();
        self.saw_first_chunk = false;
        self.pending_cr = false;
        self.data_buf.clear();
        self.has_data = false;
        self.event_type_buf.clear();
    }

    /// Build HTTP reconnect headers including `Accept: text/event-stream` and `Last-Event-ID`.
    pub fn reconnect_headers(&self) -> BTreeMap<String, String> {
        let mut h = BTreeMap::new();
        h.insert("Accept".into(), "text/event-stream".into());
        h.insert("Cache-Control".into(), "no-cache".into());
        if !self.last_event_id.is_empty() {
            h.insert("Last-Event-ID".into(), self.last_event_id.clone());
        }
        h
    }

    /// Feed an arbitrary byte chunk from the HTTP stream and return all newly dispatched events.
    pub fn feed(&mut self, mut chunk: &[u8]) -> Vec<SseEvent> {
        if self.state == EventSourceState::Closed || chunk.is_empty() {
            return Vec::new();
        }

        // Strip leading UTF-8 BOM (EF BB BF) on the very first chunk.
        if !self.saw_first_chunk {
            self.saw_first_chunk = true;
            if chunk.starts_with(&[0xEF, 0xBB, 0xBF]) {
                chunk = &chunk[3..];
            }
        }

        let mut events = Vec::new();
        let mut i = 0;

        // If previous chunk ended with `\r` and this chunk starts with `\n`, swallow the `\n`.
        if self.pending_cr {
            self.pending_cr = false;
            if chunk.first() == Some(&b'\n') {
                i = 1;
            }
        }

        while i < chunk.len() {
            let b = chunk[i];
            if b == b'\n' {
                if let Some(ev) = self.process_line() {
                    events.push(ev);
                }
                i += 1;
            } else if b == b'\r' {
                if let Some(ev) = self.process_line() {
                    events.push(ev);
                }
                if i + 1 < chunk.len() && chunk[i + 1] == b'\n' {
                    i += 2;
                } else if i + 1 == chunk.len() {
                    self.pending_cr = true;
                    i += 1;
                } else {
                    i += 1;
                }
            } else {
                self.line_buf.push(b);
                i += 1;
            }
        }

        events
    }

    fn process_line(&mut self) -> Option<SseEvent> {
        let line = String::from_utf8_lossy(&self.line_buf).into_owned();
        self.line_buf.clear();

        // Empty line dispatches the buffered event.
        if line.is_empty() {
            return self.dispatch_event();
        }

        // Comment line starts with `:` -> ignore.
        if line.starts_with(':') {
            return None;
        }

        let (field, raw_val) = match line.split_once(':') {
            Some((f, v)) => {
                // Strip a single leading U+0020 SPACE if present.
                let v = v.strip_prefix(' ').unwrap_or(v);
                (f, v)
            }
            None => (line.as_str(), ""),
        };

        match field {
            "event" => {
                self.event_type_buf.clear();
                self.event_type_buf.push_str(raw_val);
            }
            "data" => {
                if self.has_data {
                    self.data_buf.push('\n');
                }
                self.data_buf.push_str(raw_val);
                self.has_data = true;
            }
            "id" => {
                // Per HTML §9.2.6: ignore `id` field if value contains U+0000 NULL.
                if !raw_val.contains('\0') {
                    self.last_event_id.clear();
                    self.last_event_id.push_str(raw_val);
                }
            }
            "retry" => {
                if !raw_val.is_empty() && raw_val.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(ms) = raw_val.parse::<u64>() {
                        self.reconnection_time_ms = ms;
                    }
            }
            _ => {}
        }
        None
    }

    fn dispatch_event(&mut self) -> Option<SseEvent> {
        let event_type = if self.event_type_buf.is_empty() {
            "message".to_string()
        } else {
            std::mem::take(&mut self.event_type_buf)
        };
        if !self.has_data {
            self.event_type_buf.clear();
            return None;
        }
        let data = std::mem::take(&mut self.data_buf);
        self.has_data = false;
        Some(SseEvent {
            event_type,
            data,
            last_event_id: self.last_event_id.clone(),
        })
    }
}

impl fmt::Display for CorsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for CorsError {}
