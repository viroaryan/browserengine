//! Android Autofill, Credential Manager / WebAuthn Passkeys, Chrome Autoplay Policy,
//! HTML User Activation, Fullscreen/Orientation/Auto-PiP, and Tab UX coordination
//! (`F-13`, `I-03..I-08`, `I-14..I-20`, `K-01..K-05`).
//!
//! This module is 100% safe Rust (`#![forbid(unsafe_code)]`) and provides:
//! - [`AutofillEngine`]: WHATWG HTML `autocomplete` token parser, multi-signal field
//!   classifier, Luhn credit-card validator, WebOTP SMS parser, and Android
//!   `ViewStructure` JSON exporter.
//! - [`CredentialManagerBridge`]: FIDO2 / WebAuthn Level 2/3 `create()` / `get()`
//!   ceremony manager with real SHA-256 `rpIdHash`, CBOR COSE key parsing,
//!   `clientDataJSON` / `authenticatorData` verification, RP-ID origin matching,
//!   and Android Credential Manager JSON bridge.
//! - [`AutoplayPolicyEngine`] & [`MediaEngagementIndex`]: Chrome-aligned MEI scoring
//!   with hysteresis and full autoplay decision matrix.
//! - [`UserActivationTracker`]: HTML Living Standard §6.4.4 sticky + transient (5s)
//!   user activation state machine with cross-frame propagation and consumption.
//! - [`FullscreenOrientationController`]: W3C Fullscreen API, Screen Orientation Lock
//!   with Android `ActivityInfo` mapping, and Android O+ auto-PiP eligibility.
//! - [`TabUxCoordinator`]: Safe-area insets (`env(safe-area-inset-*)`), Chrome Tab
//!   Groups, W3C Web Share Level 2 / Android `ACTION_SEND` sheet, pull-to-refresh,
//!   and toolbar scroll-collapse state.
//! - [`AutofillMediaUxHub`]: Unified coordinator embedded directly into `NirvanaEngine`.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;

// ============================================================================
// Section 0: Core Primitives (JSON Builder, Base64URL, SHA-256, CBOR, Origins)
// ============================================================================

/// Lightweight zero-dependency JSON writer used for Android JNI payloads
/// (`ViewStructure`, Credential Manager requests, Share Intent payloads, and
/// diagnostic telemetry).
#[derive(Debug, Default, Clone)]
pub struct JsonBuf {
    out: String,
}

impl JsonBuf {
    /// Creates an empty JSON buffer with preallocated capacity.
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            out: String::with_capacity(cap),
        }
    }

    /// Consumes the buffer and returns the serialized JSON string.
    pub fn into_string(self) -> String {
        self.out
    }

    /// Returns the current JSON text slice.
    pub fn as_str(&self) -> &str {
        &self.out
    }

    /// Appends raw pre-formatted JSON text.
    pub fn push_raw(&mut self, s: &str) {
        self.out.push_str(s);
    }

    /// Appends a single JSON delimiter character.
    pub fn push_char(&mut self, ch: char) {
        self.out.push(ch);
    }

    /// Appends a properly escaped JSON string literal including surrounding quotes.
    pub fn push_str_quoted(&mut self, value: &str) {
        self.out.push('"');
        for ch in value.chars() {
            match ch {
                '"' => self.out.push_str("\\\""),
                '\\' => self.out.push_str("\\\\"),
                '\n' => self.out.push_str("\\n"),
                '\r' => self.out.push_str("\\r"),
                '\t' => self.out.push_str("\\t"),
                '\u{08}' => self.out.push_str("\\b"),
                '\u{0C}' => self.out.push_str("\\f"),
                c if (c as u32) < 0x20 => {
                    use std::fmt::Write;
                    let _ = write!(self.out, "\\u{:04x}", c as u32);
                }
                c => self.out.push(c),
            }
        }
        self.out.push('"');
    }

    /// Appends a JSON object key followed by a colon.
    pub fn push_key(&mut self, key: &str, comma: bool) {
        if comma {
            self.out.push(',');
        }
        self.push_str_quoted(key);
        self.out.push(':');
    }

    /// Appends a `"key":"value"` string property.
    pub fn push_kv_str(&mut self, key: &str, value: &str, comma: bool) {
        self.push_key(key, comma);
        self.push_str_quoted(value);
    }

    /// Appends a `"key":"value"` or `"key":null` optional string property.
    pub fn push_kv_opt_str(&mut self, key: &str, value: Option<&str>, comma: bool) {
        self.push_key(key, comma);
        match value {
            Some(v) => self.push_str_quoted(v),
            None => self.out.push_str("null"),
        }
    }

    /// Appends a `"key":true|false` boolean property.
    pub fn push_kv_bool(&mut self, key: &str, value: bool, comma: bool) {
        self.push_key(key, comma);
        self.out.push_str(if value { "true" } else { "false" });
    }

    /// Appends a `"key":<u64>` unsigned integer property.
    pub fn push_kv_u64(&mut self, key: &str, value: u64, comma: bool) {
        use std::fmt::Write;
        self.push_key(key, comma);
        let _ = write!(self.out, "{value}");
    }

    /// Appends a `"key":<i64>` signed integer property.
    pub fn push_kv_i64(&mut self, key: &str, value: i64, comma: bool) {
        use std::fmt::Write;
        self.push_key(key, comma);
        let _ = write!(self.out, "{value}");
    }

    /// Appends a `"key":<f64>` finite floating-point property (non-finite becomes `0`).
    pub fn push_kv_f64(&mut self, key: &str, value: f64, comma: bool) {
        use std::fmt::Write;
        self.push_key(key, comma);
        if value.is_finite() {
            let _ = write!(self.out, "{value:.4}");
        } else {
            self.out.push('0');
        }
    }
}

/// Constant-time byte-slice equality comparison (resistant to timing side channels).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Encodes raw bytes as unpadded Base64URL (RFC 4648 §5), used by WebAuthn.
pub fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
    }
    out
}

/// Decodes Base64URL (accepts both unpadded and `=`-padded inputs, plus standard `+`/`/`).
pub fn base64url_decode(input: &str) -> Result<Vec<u8>, &'static str> {
    let trimmed = input.trim_end_matches('=');
    if trimmed.len() % 4 == 1 {
        return Err("invalid base64url length");
    }
    let mut out = Vec::with_capacity((trimmed.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for byte in trimmed.bytes() {
        let val = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return Err("invalid base64url character"),
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

/// Pure-Rust FIPS 180-4 SHA-256 digest implementation for WebAuthn `rpIdHash` and
/// `clientDataHash` verification.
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
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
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
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Computes HMAC-SHA256 (RFC 2104) for deterministic virtual platform authenticator
/// assertion signatures and integrity tags.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha256(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Vec::with_capacity(64 + message.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(message);
    let inner_hash = sha256(&inner);

    let mut outer = [0u8; 96];
    outer[..64].copy_from_slice(&opad);
    outer[64..].copy_from_slice(&inner_hash);
    sha256(&outer)
}

/// Parsed web origin (`scheme://host[:port]`) used for WebAuthn RP-ID matching,
/// Autofill domain scoping, and Media Engagement Index normalization.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ParsedOrigin {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub is_ip_literal: bool,
}

impl ParsedOrigin {
    /// Parses a URL or origin string into a normalized [`ParsedOrigin`].
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let scheme_end = s.find("://")?;
        let scheme = s[..scheme_end].to_ascii_lowercase();
        if scheme.is_empty() || !scheme.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.') {
            return None;
        }
        let rest = &s[scheme_end + 3..];
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if authority.is_empty() {
            return None;
        }
        // Strip userinfo if present.
        let host_port = match authority.rfind('@') {
            Some(at) => &authority[at + 1..],
            None => authority,
        };
        if host_port.is_empty() {
            return None;
        }

        let (host, port, is_ip_literal) = if host_port.starts_with('[') {
            let close = host_port.find(']')?;
            let ipv6 = host_port[1..close].to_ascii_lowercase();
            let after = &host_port[close + 1..];
            let port = if let Some(p_str) = after.strip_prefix(':') {
                Some(p_str.parse::<u16>().ok()?)
            } else if after.is_empty() {
                None
            } else {
                return None;
            };
            (ipv6, port, true)
        } else if let Some(colon) = host_port.rfind(':') {
            let h = host_port[..colon].trim_end_matches('.').to_ascii_lowercase();
            let p_str = &host_port[colon + 1..];
            let port = if p_str.is_empty() {
                None
            } else {
                Some(p_str.parse::<u16>().ok()?)
            };
            let is_ip = is_ipv4_literal(&h);
            (h, port, is_ip)
        } else {
            let h = host_port.trim_end_matches('.').to_ascii_lowercase();
            let is_ip = is_ipv4_literal(&h);
            (h, None, is_ip)
        };

        if host.is_empty() || host.contains(char::is_whitespace) {
            return None;
        }
        let default_port = match scheme.as_str() {
            "https" | "wss" => Some(443),
            "http" | "ws" => Some(80),
            _ => None,
        };
        let normalized_port = if port == default_port { None } else { port };
        Some(Self {
            scheme,
            host,
            port: normalized_port,
            is_ip_literal,
        })
    }

    /// Returns the canonical origin serialization (`scheme://host[:port]`).
    pub fn canonical(&self) -> String {
        let host_disp = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match self.port {
            Some(p) => format!("{}://{}:{}", self.scheme, host_disp, p),
            None => format!("{}://{}", self.scheme, host_disp),
        }
    }

    /// Returns true if the origin is a potentially trustworthy secure context
    /// per W3C Secure Contexts (`https`, `wss`, or loopback `localhost` / `127.0.0.1` / `::1`).
    pub fn is_secure_context(&self) -> bool {
        if self.scheme == "https" || self.scheme == "wss" {
            return true;
        }
        if self.scheme == "http" || self.scheme == "ws" {
            return self.host == "localhost"
                || self.host.ends_with(".localhost")
                || self.host == "127.0.0.1"
                || self.host == "::1";
        }
        false
    }
}

/// Returns true if `host` is a dotted-quad IPv4 literal.
fn is_ipv4_literal(host: &str) -> bool {
    let mut parts = host.split('.');
    let mut count = 0usize;
    for part in parts.by_ref() {
        if part.is_empty() || part.parse::<u8>().is_err() {
            return false;
        }
        count += 1;
    }
    count == 4
}

/// Checks whether a domain is a known public suffix (eTLD) that cannot be claimed
/// as a WebAuthn Relying Party ID.
pub fn is_public_suffix(domain: &str) -> bool {
    let d = domain.trim_end_matches('.').to_ascii_lowercase();
    if d.is_empty() {
        return true;
    }
    // Single-label domains (except localhost) are TLDs/public suffixes.
    if !d.contains('.') {
        return d != "localhost";
    }
    const MULTI_PART_PUBLIC_SUFFIXES: &[&str] = &[
        "co.uk", "org.uk", "ac.uk", "gov.uk", "me.uk", "net.uk",
        "com.au", "net.au", "org.au", "edu.au", "gov.au",
        "co.jp", "ne.jp", "or.jp", "ac.jp", "go.jp",
        "co.in", "net.in", "org.in", "gov.in", "ac.in", "nic.in",
        "com.br", "net.br", "org.br", "gov.br",
        "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn",
        "co.kr", "or.kr", "ne.kr", "go.kr",
        "com.mx", "org.mx", "gob.mx",
        "com.sg", "org.sg", "edu.sg", "gov.sg",
        "com.hk", "org.hk", "edu.hk", "gov.hk",
        "com.tw", "org.tw", "edu.tw", "gov.tw",
        "co.nz", "net.nz", "org.nz", "govt.nz",
        "co.za", "org.za", "gov.za", "ac.za",
        "com.tr", "org.tr", "gov.tr", "edu.tr",
        "com.ar", "org.ar", "gov.ar",
        "com.pl", "net.pl", "org.pl",
        "github.io", "gitlab.io", "pages.dev", "workers.dev",
        "vercel.app", "netlify.app", "herokuapp.com", "appspot.com",
        "firebaseapp.com", "web.app", "cloudfront.net", "s3.amazonaws.com",
        "azurewebsites.net", "blogspot.com", "wordpress.com",
    ];
    MULTI_PART_PUBLIC_SUFFIXES.contains(&d.as_str())
}

/// Normalizes an origin string to its canonical `scheme://host[:port]` form,
/// or returns a lowercased trimmed string if not a standard URL.
pub fn normalize_origin(raw: &str) -> String {
    match ParsedOrigin::parse(raw) {
        Some(p) => p.canonical(),
        None => raw.trim().to_ascii_lowercase(),
    }
}

// ============================================================================
// Section 1: Android Autofill Engine & Field Classification (I-03..I-05, K-01)
// ============================================================================

/// Standardized WHATWG HTML Living Standard §4.10.18.7 `autocomplete` field tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AutocompleteToken {
    Off,
    On,
    Name,
    HonorificPrefix,
    GivenName,
    AdditionalName,
    FamilyName,
    HonorificSuffix,
    Nickname,
    Username,
    NewPassword,
    CurrentPassword,
    OneTimeCode,
    OrganizationTitle,
    Organization,
    StreetAddress,
    AddressLine1,
    AddressLine2,
    AddressLine3,
    AddressLevel4,
    AddressLevel3,
    AddressLevel2,
    AddressLevel1,
    Country,
    CountryName,
    PostalCode,
    CcName,
    CcGivenName,
    CcAdditionalName,
    CcFamilyName,
    CcNumber,
    CcExp,
    CcExpMonth,
    CcExpYear,
    CcCsc,
    CcType,
    TransactionCurrency,
    TransactionAmount,
    Language,
    Bday,
    BdayDay,
    BdayMonth,
    BdayYear,
    Sex,
    Url,
    Photo,
    Tel,
    TelCountryCode,
    TelNational,
    TelAreaCode,
    TelLocal,
    TelLocalPrefix,
    TelLocalSuffix,
    TelExtension,
    Impp,
    Email,
    WebAuthn,
    Unknown,
}

impl AutocompleteToken {
    /// Parses a single lowercase HTML `autocomplete` token.
    pub fn from_html_token(token: &str) -> Self {
        match token.trim().to_ascii_lowercase().as_str() {
            "off" => Self::Off,
            "on" => Self::On,
            "name" => Self::Name,
            "honorific-prefix" => Self::HonorificPrefix,
            "given-name" => Self::GivenName,
            "additional-name" => Self::AdditionalName,
            "family-name" => Self::FamilyName,
            "honorific-suffix" => Self::HonorificSuffix,
            "nickname" => Self::Nickname,
            "username" => Self::Username,
            "new-password" => Self::NewPassword,
            "current-password" => Self::CurrentPassword,
            "one-time-code" => Self::OneTimeCode,
            "organization-title" => Self::OrganizationTitle,
            "organization" => Self::Organization,
            "street-address" => Self::StreetAddress,
            "address-line1" => Self::AddressLine1,
            "address-line2" => Self::AddressLine2,
            "address-line3" => Self::AddressLine3,
            "address-level4" => Self::AddressLevel4,
            "address-level3" => Self::AddressLevel3,
            "address-level2" => Self::AddressLevel2,
            "address-level1" => Self::AddressLevel1,
            "country" => Self::Country,
            "country-name" => Self::CountryName,
            "postal-code" => Self::PostalCode,
            "cc-name" => Self::CcName,
            "cc-given-name" => Self::CcGivenName,
            "cc-additional-name" => Self::CcAdditionalName,
            "cc-family-name" => Self::CcFamilyName,
            "cc-number" => Self::CcNumber,
            "cc-exp" => Self::CcExp,
            "cc-exp-month" => Self::CcExpMonth,
            "cc-exp-year" => Self::CcExpYear,
            "cc-csc" => Self::CcCsc,
            "cc-type" => Self::CcType,
            "transaction-currency" => Self::TransactionCurrency,
            "transaction-amount" => Self::TransactionAmount,
            "language" => Self::Language,
            "bday" => Self::Bday,
            "bday-day" => Self::BdayDay,
            "bday-month" => Self::BdayMonth,
            "bday-year" => Self::BdayYear,
            "sex" => Self::Sex,
            "url" => Self::Url,
            "photo" => Self::Photo,
            "tel" => Self::Tel,
            "tel-country-code" => Self::TelCountryCode,
            "tel-national" => Self::TelNational,
            "tel-area-code" => Self::TelAreaCode,
            "tel-local" => Self::TelLocal,
            "tel-local-prefix" => Self::TelLocalPrefix,
            "tel-local-suffix" => Self::TelLocalSuffix,
            "tel-extension" => Self::TelExtension,
            "impp" => Self::Impp,
            "email" => Self::Email,
            "webauthn" => Self::WebAuthn,
            _ => Self::Unknown,
        }
    }

    /// Returns the canonical HTML `autocomplete` token string.
    pub fn as_html_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Name => "name",
            Self::HonorificPrefix => "honorific-prefix",
            Self::GivenName => "given-name",
            Self::AdditionalName => "additional-name",
            Self::FamilyName => "family-name",
            Self::HonorificSuffix => "honorific-suffix",
            Self::Nickname => "nickname",
            Self::Username => "username",
            Self::NewPassword => "new-password",
            Self::CurrentPassword => "current-password",
            Self::OneTimeCode => "one-time-code",
            Self::OrganizationTitle => "organization-title",
            Self::Organization => "organization",
            Self::StreetAddress => "street-address",
            Self::AddressLine1 => "address-line1",
            Self::AddressLine2 => "address-line2",
            Self::AddressLine3 => "address-line3",
            Self::AddressLevel4 => "address-level4",
            Self::AddressLevel3 => "address-level3",
            Self::AddressLevel2 => "address-level2",
            Self::AddressLevel1 => "address-level1",
            Self::Country => "country",
            Self::CountryName => "country-name",
            Self::PostalCode => "postal-code",
            Self::CcName => "cc-name",
            Self::CcGivenName => "cc-given-name",
            Self::CcAdditionalName => "cc-additional-name",
            Self::CcFamilyName => "cc-family-name",
            Self::CcNumber => "cc-number",
            Self::CcExp => "cc-exp",
            Self::CcExpMonth => "cc-exp-month",
            Self::CcExpYear => "cc-exp-year",
            Self::CcCsc => "cc-csc",
            Self::CcType => "cc-type",
            Self::TransactionCurrency => "transaction-currency",
            Self::TransactionAmount => "transaction-amount",
            Self::Language => "language",
            Self::Bday => "bday",
            Self::BdayDay => "bday-day",
            Self::BdayMonth => "bday-month",
            Self::BdayYear => "bday-year",
            Self::Sex => "sex",
            Self::Url => "url",
            Self::Photo => "photo",
            Self::Tel => "tel",
            Self::TelCountryCode => "tel-country-code",
            Self::TelNational => "tel-national",
            Self::TelAreaCode => "tel-area-code",
            Self::TelLocal => "tel-local",
            Self::TelLocalPrefix => "tel-local-prefix",
            Self::TelLocalSuffix => "tel-local-suffix",
            Self::TelExtension => "tel-extension",
            Self::Impp => "impp",
            Self::Email => "email",
            Self::WebAuthn => "webauthn",
            Self::Unknown => "unknown",
        }
    }

    /// Maps this HTML token to the official Android `androidx.autofill.HintConstants` /
    /// `android.view.View.AUTOFILL_HINT_*` constant string.
    pub fn android_autofill_hint(self) -> Option<&'static str> {
        match self {
            Self::Name => Some("personName"),
            Self::HonorificPrefix => Some("personNamePrefix"),
            Self::GivenName => Some("personGivenName"),
            Self::AdditionalName => Some("personMiddleName"),
            Self::FamilyName => Some("personFamilyName"),
            Self::HonorificSuffix => Some("personNameSuffix"),
            Self::Username => Some("username"),
            Self::NewPassword => Some("newPassword"),
            Self::CurrentPassword => Some("password"),
            Self::OneTimeCode => Some("smsOTPCode"),
            Self::StreetAddress => Some("postalAddress"),
            Self::AddressLine1 => Some("streetAddress"),
            Self::AddressLine2 => Some("extendedAddress"),
            Self::AddressLevel2 => Some("addressLocality"),
            Self::AddressLevel1 => Some("addressRegion"),
            Self::Country | Self::CountryName => Some("addressCountry"),
            Self::PostalCode => Some("postalCode"),
            Self::CcNumber => Some("creditCardNumber"),
            Self::CcExp => Some("creditCardExpirationDate"),
            Self::CcExpMonth => Some("creditCardExpirationMonth"),
            Self::CcExpYear => Some("creditCardExpirationYear"),
            Self::CcCsc => Some("creditCardSecurityCode"),
            Self::Bday => Some("birthDateFull"),
            Self::BdayDay => Some("birthDateDay"),
            Self::BdayMonth => Some("birthDateMonth"),
            Self::BdayYear => Some("birthDateYear"),
            Self::Sex => Some("gender"),
            Self::Tel => Some("phoneNumber"),
            Self::TelCountryCode => Some("phoneCountryCode"),
            Self::TelNational => Some("phoneNational"),
            Self::TelLocal => Some("phoneNumberDevice"),
            Self::Email => Some("emailAddress"),
            Self::WebAuthn => Some("webauthn"),
            _ => None,
        }
    }

    /// Returns true if this token represents sensitive credential or payment data
    /// that must be marked `isSensitive = true` in Android `ViewStructure`.
    pub fn is_sensitive(self) -> bool {
        matches!(
            self,
            Self::CurrentPassword
                | Self::NewPassword
                | Self::OneTimeCode
                | Self::CcNumber
                | Self::CcCsc
                | Self::CcExp
                | Self::CcExpMonth
                | Self::CcExpYear
        )
    }

    /// Returns true if this token belongs to a payment card fieldset.
    pub fn is_payment_field(self) -> bool {
        matches!(
            self,
            Self::CcName
                | Self::CcGivenName
                | Self::CcAdditionalName
                | Self::CcFamilyName
                | Self::CcNumber
                | Self::CcExp
                | Self::CcExpMonth
                | Self::CcExpYear
                | Self::CcCsc
                | Self::CcType
        )
    }

    /// Returns true if this token belongs to a login/authentication fieldset.
    pub fn is_credential_field(self) -> bool {
        matches!(
            self,
            Self::Username
                | Self::CurrentPassword
                | Self::NewPassword
                | Self::OneTimeCode
                | Self::WebAuthn
        )
    }

    /// Returns true if this token belongs to a contact/address profile fieldset.
    pub fn is_address_or_identity_field(self) -> bool {
        matches!(
            self,
            Self::Name
                | Self::HonorificPrefix
                | Self::GivenName
                | Self::AdditionalName
                | Self::FamilyName
                | Self::HonorificSuffix
                | Self::Nickname
                | Self::Organization
                | Self::OrganizationTitle
                | Self::StreetAddress
                | Self::AddressLine1
                | Self::AddressLine2
                | Self::AddressLine3
                | Self::AddressLevel4
                | Self::AddressLevel3
                | Self::AddressLevel2
                | Self::AddressLevel1
                | Self::Country
                | Self::CountryName
                | Self::PostalCode
                | Self::Email
                | Self::Tel
                | Self::TelCountryCode
                | Self::TelNational
                | Self::TelAreaCode
                | Self::TelLocal
                | Self::Bday
                | Self::BdayDay
                | Self::BdayMonth
                | Self::BdayYear
        )
    }

    /// Returns true if this token supports contact-type prefixes (`home`, `work`, `mobile`, `fax`, `pager`).
    pub fn accepts_contact_prefix(self) -> bool {
        matches!(
            self,
            Self::Tel
                | Self::TelCountryCode
                | Self::TelNational
                | Self::TelAreaCode
                | Self::TelLocal
                | Self::TelLocalPrefix
                | Self::TelLocalSuffix
                | Self::TelExtension
                | Self::Email
                | Self::Impp
        )
    }
}

/// Optional shipping/billing qualifier in an HTML `autocomplete` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AutocompleteAddressKind {
    Shipping,
    Billing,
}

/// Optional contact qualifier in an HTML `autocomplete` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AutocompleteContactKind {
    Home,
    Work,
    Mobile,
    Fax,
    Pager,
}

/// Structured result of parsing an HTML `autocomplete` attribute string per
/// WHATWG HTML §4.10.18.7 (`[section-*] [shipping|billing] [home|work|...] <token> [webauthn]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAutocomplete {
    pub section: Option<String>,
    pub address_kind: Option<AutocompleteAddressKind>,
    pub contact_kind: Option<AutocompleteContactKind>,
    pub token: AutocompleteToken,
    pub webauthn_conditional: bool,
    pub is_valid: bool,
}

impl ParsedAutocomplete {
    /// Parses a raw HTML `autocomplete` attribute value according to the WHATWG grammar.
    pub fn parse(raw: &str) -> Self {
        let tokens: Vec<String> = raw
            .split_ascii_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();

        if tokens.is_empty() {
            return Self {
                section: None,
                address_kind: None,
                contact_kind: None,
                token: AutocompleteToken::Unknown,
                webauthn_conditional: false,
                is_valid: false,
            };
        }

        if tokens.len() == 1 {
            let tok = AutocompleteToken::from_html_token(&tokens[0]);
            return Self {
                section: None,
                address_kind: None,
                contact_kind: None,
                token: tok,
                webauthn_conditional: tok == AutocompleteToken::WebAuthn,
                is_valid: tok != AutocompleteToken::Unknown,
            };
        }

        let mut end = tokens.len();
        let mut webauthn_conditional = false;
        if tokens[end - 1] == "webauthn" {
            webauthn_conditional = true;
            end -= 1;
        }
        if end == 0 {
            return Self {
                section: None,
                address_kind: None,
                contact_kind: None,
                token: AutocompleteToken::WebAuthn,
                webauthn_conditional: true,
                is_valid: true,
            };
        }

        let mut idx = 0usize;
        let mut section = None;
        if idx < end - 1 && tokens[idx].starts_with("section-") && tokens[idx].len() > 8 {
            section = Some(tokens[idx].clone());
            idx += 1;
        }

        let mut address_kind = None;
        if idx < end - 1 {
            match tokens[idx].as_str() {
                "shipping" => {
                    address_kind = Some(AutocompleteAddressKind::Shipping);
                    idx += 1;
                }
                "billing" => {
                    address_kind = Some(AutocompleteAddressKind::Billing);
                    idx += 1;
                }
                _ => {}
            }
        }

        let mut contact_kind = None;
        if idx < end - 1 {
            match tokens[idx].as_str() {
                "home" => {
                    contact_kind = Some(AutocompleteContactKind::Home);
                    idx += 1;
                }
                "work" => {
                    contact_kind = Some(AutocompleteContactKind::Work);
                    idx += 1;
                }
                "mobile" => {
                    contact_kind = Some(AutocompleteContactKind::Mobile);
                    idx += 1;
                }
                "fax" => {
                    contact_kind = Some(AutocompleteContactKind::Fax);
                    idx += 1;
                }
                "pager" => {
                    contact_kind = Some(AutocompleteContactKind::Pager);
                    idx += 1;
                }
                _ => {}
            }
        }

        // Remaining token must be the single field token.
        if idx != end - 1 {
            return Self {
                section,
                address_kind,
                contact_kind,
                token: AutocompleteToken::Unknown,
                webauthn_conditional,
                is_valid: false,
            };
        }

        let field_tok = AutocompleteToken::from_html_token(&tokens[idx]);
        let valid_contact = contact_kind.is_none() || field_tok.accepts_contact_prefix();
        let is_valid = field_tok != AutocompleteToken::Unknown
            && field_tok != AutocompleteToken::On
            && field_tok != AutocompleteToken::Off
            && valid_contact;

        Self {
            section,
            address_kind,
            contact_kind,
            token: field_tok,
            webauthn_conditional,
            is_valid,
        }
    }
}

/// Payment card network identified by BIN/IIN prefix and length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CardNetwork {
    Visa,
    Mastercard,
    Amex,
    Discover,
    Jcb,
    DinersClub,
    UnionPay,
    Unknown,
}

impl CardNetwork {
    /// Detects the card network from a raw card number string (digits, spaces, or hyphens).
    pub fn detect(raw_number: &str) -> Self {
        let digits: String = raw_number.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() < 4 {
            return Self::Unknown;
        }
        let p2: u32 = digits[..2].parse().unwrap_or(0);
        let p4: u32 = digits[..4].parse().unwrap_or(0);
        let p6: u32 = if digits.len() >= 6 {
            digits[..6].parse().unwrap_or(0)
        } else {
            0
        };

        if digits.starts_with('4') {
            Self::Visa
        } else if (51..=55).contains(&p2) || (2221..=2720).contains(&p4) {
            Self::Mastercard
        } else if p2 == 34 || p2 == 37 {
            Self::Amex
        } else if p4 == 6011
            || p2 == 65
            || (644..=649).contains(&(p4 / 10))
            || (622126..=622925).contains(&p6)
        {
            Self::Discover
        } else if (3528..=3589).contains(&p4) {
            Self::Jcb
        } else if p2 == 36 || p2 == 38 || (300..=305).contains(&(p4 / 10)) {
            Self::DinersClub
        } else if p2 == 62 {
            Self::UnionPay
        } else {
            Self::Unknown
        }
    }

    /// Expected security code (CVV/CVC/CID) digit length for this network.
    pub fn expected_csc_len(self) -> usize {
        match self {
            Self::Amex => 4,
            _ => 3,
        }
    }

    /// Canonical display name for UI badges and `cc-type` autofill.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Visa => "Visa",
            Self::Mastercard => "Mastercard",
            Self::Amex => "American Express",
            Self::Discover => "Discover",
            Self::Jcb => "JCB",
            Self::DinersClub => "Diners Club",
            Self::UnionPay => "UnionPay",
            Self::Unknown => "Card",
        }
    }
}

/// Validates a payment card number using the ISO/IEC 7812-1 Luhn mod-10 algorithm.
///
/// Accepts raw strings with spaces or hyphens; rejects inputs containing non-digit,
/// non-separator characters or lengths outside `12..=19`.
pub fn luhn_validate(raw_number: &str) -> bool {
    let mut digits = Vec::with_capacity(19);
    for ch in raw_number.chars() {
        if ch.is_ascii_digit() {
            digits.push((ch as u8) - b'0');
        } else if ch == ' ' || ch == '-' {
            continue;
        } else {
            return false;
        }
    }
    if !(12..=19).contains(&digits.len()) {
        return false;
    }
    // Reject all-zero numbers.
    if digits.iter().all(|&d| d == 0) {
        return false;
    }
    let mut sum: u32 = 0;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut v = d as u32;
        if double {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
        double = !double;
    }
    sum % 10 == 0
}

/// Formats a card number with network-appropriate spacing (`4-6-5` for Amex, `4-4-4-4` otherwise).
pub fn format_card_number(raw_number: &str) -> String {
    let digits: String = raw_number.chars().filter(|c| c.is_ascii_digit()).collect();
    let network = CardNetwork::detect(&digits);
    let mut out = String::with_capacity(digits.len() + 4);
    if network == CardNetwork::Amex {
        for (i, ch) in digits.chars().enumerate() {
            if i == 4 || i == 10 {
                out.push(' ');
            }
            out.push(ch);
        }
    } else {
        for (i, ch) in digits.chars().enumerate() {
            if i > 0 && i % 4 == 0 {
                out.push(' ');
            }
            out.push(ch);
        }
    }
    out
}

/// Returns a safe masked card label such as `"•••• 4242"`.
pub fn mask_card_number(raw_number: &str) -> String {
    let digits: String = raw_number.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() < 4 {
        return "••••".to_string();
    }
    format!("•••• {}", &digits[digits.len() - 4..])
}

/// Parses a credit card expiration string (`MM/YY`, `MM/YYYY`, `YYYY-MM`, or `MMYY`)
/// into `(month, full_year)`.
pub fn parse_card_expiry(raw: &str) -> Option<(u8, u16)> {
    let s = raw.trim();
    if let Some((a, b)) = s.split_once('/').or_else(|| s.split_once('-')) {
        let a = a.trim();
        let b = b.trim();
        if a.len() == 4 && b.len() <= 2 {
            // YYYY-MM
            let year: u16 = a.parse().ok()?;
            let month: u8 = b.parse().ok()?;
            if (1..=12).contains(&month) && (2000..=2199).contains(&year) {
                return Some((month, year));
            }
            return None;
        }
        let month: u8 = a.parse().ok()?;
        let mut year: u16 = b.parse().ok()?;
        if b.len() == 2 {
            year += 2000;
        }
        if (1..=12).contains(&month) && (2000..=2199).contains(&year) {
            return Some((month, year));
        }
        return None;
    }
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 4 {
        let month: u8 = digits[..2].parse().ok()?;
        let year: u16 = 2000 + digits[2..4].parse::<u16>().ok()?;
        if (1..=12).contains(&month) {
            return Some((month, year));
        }
    } else if digits.len() == 6 {
        let month: u8 = digits[..2].parse().ok()?;
        let year: u16 = digits[2..6].parse().ok()?;
        if (1..=12).contains(&month) && (2000..=2199).contains(&year) {
            return Some((month, year));
        }
    }
    None
}

/// Bounding rectangle in CSS/view pixels for Android `ViewStructure` geometry.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FieldRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Descriptor of an HTML form control extracted from the DOM for autofill classification.
#[derive(Debug, Clone, Default)]
pub struct FormFieldDescriptor {
    pub node_id: u64,
    pub form_id: Option<u64>,
    pub tag_name: String,
    pub input_type: String,
    pub name: String,
    pub id: String,
    pub autocomplete: String,
    pub placeholder: String,
    pub aria_label: String,
    pub label_text: String,
    pub inputmode: String,
    pub pattern: String,
    pub max_length: Option<usize>,
    pub is_visible: bool,
    pub is_readonly: bool,
    pub is_disabled: bool,
    pub bounds: FieldRect,
    pub value: String,
}

/// Provenance of a field classification decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassificationSource {
    HtmlAutocompleteAttr,
    InputTypeAttribute,
    HeuristicAttributes,
    FormContextInference,
    Unclassified,
}

/// Result of classifying a single [`FormFieldDescriptor`].
#[derive(Debug, Clone, PartialEq)]
pub struct FieldClassification {
    pub node_id: u64,
    pub token: AutocompleteToken,
    pub confidence: f32,
    pub source: ClassificationSource,
    pub webauthn_conditional: bool,
    pub section: Option<String>,
    pub address_kind: Option<AutocompleteAddressKind>,
    pub contact_kind: Option<AutocompleteContactKind>,
}

/// Multi-signal HTML form field classifier combining WHATWG `autocomplete` parsing,
/// input type semantics, attribute/label heuristics, and cross-field form context.
#[derive(Debug, Default, Clone)]
pub struct AutofillFieldClassifier {
    /// Whether to honor `autocomplete="off"` or still classify for credential managers.
    pub respect_autocomplete_off: bool,
}

impl AutofillFieldClassifier {
    /// Creates a new classifier with Chrome-aligned defaults (heuristic credential
    /// classification still runs on `autocomplete="off"` login forms).
    pub fn new() -> Self {
        Self {
            respect_autocomplete_off: false,
        }
    }

    /// Classifies a single form field in isolation.
    pub fn classify_field(&self, field: &FormFieldDescriptor) -> FieldClassification {
        let parsed = ParsedAutocomplete::parse(&field.autocomplete);
        if parsed.is_valid && parsed.token != AutocompleteToken::On {
            if parsed.token == AutocompleteToken::Off && self.respect_autocomplete_off {
                return FieldClassification {
                    node_id: field.node_id,
                    token: AutocompleteToken::Off,
                    confidence: 1.0,
                    source: ClassificationSource::HtmlAutocompleteAttr,
                    webauthn_conditional: false,
                    section: None,
                    address_kind: None,
                    contact_kind: None,
                };
            }
            if parsed.token != AutocompleteToken::Off {
                return FieldClassification {
                    node_id: field.node_id,
                    token: parsed.token,
                    confidence: 0.98,
                    source: ClassificationSource::HtmlAutocompleteAttr,
                    webauthn_conditional: parsed.webauthn_conditional,
                    section: parsed.section,
                    address_kind: parsed.address_kind,
                    contact_kind: parsed.contact_kind,
                };
            }
        }

        let input_type = field.input_type.trim().to_ascii_lowercase();
        let corpus = build_signal_corpus(field);

        // Strong input type cues first.
        if input_type == "email" {
            return FieldClassification {
                node_id: field.node_id,
                token: AutocompleteToken::Email,
                confidence: 0.92,
                source: ClassificationSource::InputTypeAttribute,
                webauthn_conditional: parsed.webauthn_conditional,
                section: parsed.section,
                address_kind: parsed.address_kind,
                contact_kind: parsed.contact_kind,
            };
        }
        if input_type == "password" {
            let tok = if contains_any(&corpus, &["new_pass", "new-pass", "newpass", "confirm", "repeat", "retype", "create_pass", "signup"]) {
                AutocompleteToken::NewPassword
            } else {
                AutocompleteToken::CurrentPassword
            };
            return FieldClassification {
                node_id: field.node_id,
                token: tok,
                confidence: 0.90,
                source: ClassificationSource::InputTypeAttribute,
                webauthn_conditional: parsed.webauthn_conditional,
                section: parsed.section,
                address_kind: parsed.address_kind,
                contact_kind: parsed.contact_kind,
            };
        }
        if input_type == "tel" {
            let tok = if is_otp_signal(&corpus, field) {
                AutocompleteToken::OneTimeCode
            } else if contains_any(&corpus, &["card", "ccnum", "cc_num", "credit"]) {
                AutocompleteToken::CcNumber
            } else if contains_any(&corpus, &["cvv", "cvc", "csc", "security code"]) {
                AutocompleteToken::CcCsc
            } else if contains_any(&corpus, &["expir", "mm/yy", "cc-exp", "ccexp"]) {
                AutocompleteToken::CcExp
            } else {
                AutocompleteToken::Tel
            };
            return FieldClassification {
                node_id: field.node_id,
                token: tok,
                confidence: 0.86,
                source: ClassificationSource::InputTypeAttribute,
                webauthn_conditional: parsed.webauthn_conditional,
                section: parsed.section,
                address_kind: parsed.address_kind,
                contact_kind: parsed.contact_kind,
            };
        }

        // Heuristic attribute/label scoring.
        if let Some((token, confidence)) = classify_heuristically(&corpus, field) {
            return FieldClassification {
                node_id: field.node_id,
                token,
                confidence,
                source: ClassificationSource::HeuristicAttributes,
                webauthn_conditional: parsed.webauthn_conditional,
                section: parsed.section,
                address_kind: parsed.address_kind,
                contact_kind: parsed.contact_kind,
            };
        }

        FieldClassification {
            node_id: field.node_id,
            token: AutocompleteToken::Unknown,
            confidence: 0.0,
            source: ClassificationSource::Unclassified,
            webauthn_conditional: parsed.webauthn_conditional,
            section: parsed.section,
            address_kind: parsed.address_kind,
            contact_kind: parsed.contact_kind,
        }
    }

    /// Classifies an entire form's fields together, applying cross-field context
    /// disambiguation (e.g., multiple password fields -> `NewPassword`, username
    /// preceding a password field, CSC adjacent to credit card number).
    pub fn classify_form(&self, fields: &[FormFieldDescriptor]) -> Vec<FieldClassification> {
        let mut results: Vec<FieldClassification> = fields.iter().map(|f| self.classify_field(f)).collect();

        // Count password fields per form_id to distinguish login vs registration/change-password.
        let mut pw_indices_by_form: HashMap<Option<u64>, Vec<usize>> = HashMap::new();
        for (idx, (field, cls)) in fields.iter().zip(results.iter()).enumerate() {
            if matches!(cls.token, AutocompleteToken::CurrentPassword | AutocompleteToken::NewPassword) {
                pw_indices_by_form.entry(field.form_id).or_default().push(idx);
            }
        }

        for indices in pw_indices_by_form.values() {
            if indices.len() >= 2 {
                // If 2 password fields: likely signup (both new-password) unless first is explicitly current-password.
                // If 3 password fields: change-password (0 = current, 1 & 2 = new).
                if indices.len() == 2 {
                    for &i in indices {
                        if results[i].source != ClassificationSource::HtmlAutocompleteAttr {
                            results[i].token = AutocompleteToken::NewPassword;
                            results[i].source = ClassificationSource::FormContextInference;
                            results[i].confidence = results[i].confidence.max(0.88);
                        }
                    }
                } else {
                    for (pos, &i) in indices.iter().enumerate() {
                        if results[i].source != ClassificationSource::HtmlAutocompleteAttr {
                            results[i].token = if pos == 0 {
                                AutocompleteToken::CurrentPassword
                            } else {
                                AutocompleteToken::NewPassword
                            };
                            results[i].source = ClassificationSource::FormContextInference;
                            results[i].confidence = results[i].confidence.max(0.88);
                        }
                    }
                }
            }
        }

        // If an unclassified text field immediately precedes a password field in the same form,
        // infer it as Username.
        for i in 1..fields.len() {
            if matches!(
                results[i].token,
                AutocompleteToken::CurrentPassword | AutocompleteToken::NewPassword
            ) && fields[i].form_id == fields[i - 1].form_id
                && results[i - 1].token == AutocompleteToken::Unknown
                && matches!(
                    fields[i - 1].input_type.to_ascii_lowercase().as_str(),
                    "" | "text"
                )
            {
                results[i - 1].token = AutocompleteToken::Username;
                results[i - 1].confidence = 0.80;
                results[i - 1].source = ClassificationSource::FormContextInference;
            }
        }

        // If an unclassified 3-4 digit max_length field appears in a form with a CcNumber,
        // infer it as CcCsc.
        let forms_with_cc: HashSet<Option<u64>> = fields
            .iter()
            .zip(results.iter())
            .filter(|(_, c)| c.token == AutocompleteToken::CcNumber)
            .map(|(f, _)| f.form_id)
            .collect();

        for (field, cls) in fields.iter().zip(results.iter_mut()) {
            if cls.token == AutocompleteToken::Unknown
                && forms_with_cc.contains(&field.form_id)
                && matches!(field.max_length, Some(3 | 4))
            {
                cls.token = AutocompleteToken::CcCsc;
                cls.confidence = 0.78;
                cls.source = ClassificationSource::FormContextInference;
            }
        }

        results
    }
}

fn build_signal_corpus(field: &FormFieldDescriptor) -> String {
    let mut s = String::with_capacity(128);
    for part in [
        &field.name,
        &field.id,
        &field.placeholder,
        &field.aria_label,
        &field.label_text,
    ] {
        if !part.is_empty() {
            s.push(' ');
            s.push_str(&part.to_ascii_lowercase());
        }
    }
    s
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn is_otp_signal(corpus: &str, field: &FormFieldDescriptor) -> bool {
    let has_otp_word = contains_any(
        corpus,
        &[
            "one-time",
            "one_time",
            "onetime",
            "otp",
            "totp",
            "2fa",
            "mfa",
            "verification code",
            "security code",
            "sms code",
            "passcode",
            "auth code",
            "pin code",
        ],
    );
    if !has_otp_word {
        return false;
    }
    // Exclude credit card security code.
    if contains_any(corpus, &["cvv", "cvc", "csc", "card"]) {
        return false;
    }
    field.max_length.map_or(true, |m| (4..=8).contains(&m))
        || field.inputmode.eq_ignore_ascii_case("numeric")
        || has_otp_word
}

fn classify_heuristically(
    corpus: &str,
    field: &FormFieldDescriptor,
) -> Option<(AutocompleteToken, f32)> {
    if is_otp_signal(corpus, field) {
        return Some((AutocompleteToken::OneTimeCode, 0.87));
    }
    if contains_any(corpus, &["cc-number", "cc_number", "ccnum", "cardnumber", "card_number", "card-number", "credit card number", "card number"]) {
        return Some((AutocompleteToken::CcNumber, 0.88));
    }
    if contains_any(corpus, &["cvv", "cvc", "cc-csc", "cc_csc", "card security", "security code"]) {
        return Some((AutocompleteToken::CcCsc, 0.86));
    }
    if contains_any(corpus, &["cc-exp-month", "exp_month", "expmonth", "expiry month", "expiration month"]) {
        return Some((AutocompleteToken::CcExpMonth, 0.85));
    }
    if contains_any(corpus, &["cc-exp-year", "exp_year", "expyear", "expiry year", "expiration year"]) {
        return Some((AutocompleteToken::CcExpYear, 0.85));
    }
    if contains_any(corpus, &["cc-exp", "ccexp", "exp_date", "expiration", "expiry", "mm/yy", "mm / yy"]) {
        return Some((AutocompleteToken::CcExp, 0.84));
    }
    if contains_any(corpus, &["cardholder", "name on card", "cc-name", "ccname"]) {
        return Some((AutocompleteToken::CcName, 0.85));
    }
    if contains_any(corpus, &["email", "e-mail", "mail_addr"]) {
        return Some((AutocompleteToken::Email, 0.86));
    }
    if contains_any(corpus, &["username", "user_name", "user-name", "userid", "login_id", "handle"]) {
        return Some((AutocompleteToken::Username, 0.84));
    }
    if contains_any(corpus, &["phone", "mobile", "telephone", "cellphone", "tel_num"]) {
        return Some((AutocompleteToken::Tel, 0.84));
    }
    if contains_any(corpus, &["postal", "postcode", "zip_code", "zipcode", "zip-code", "pincode", "pin code"]) || corpus.split_whitespace().any(|w| w == "zip") {
        return Some((AutocompleteToken::PostalCode, 0.86));
    }
    if contains_any(corpus, &["address2", "addr2", "address_2", "address-2", "apt", "suite", "apartment", "unit"]) {
        return Some((AutocompleteToken::AddressLine2, 0.80));
    }
    if contains_any(corpus, &["street", "address1", "addr1", "address_1", "address-1", "street_address", "shipping address", "billing address"]) {
        return Some((AutocompleteToken::StreetAddress, 0.82));
    }
    if contains_any(corpus, &["city", "town", "locality", "suburb"]) {
        return Some((AutocompleteToken::AddressLevel2, 0.80));
    }
    if contains_any(corpus, &["state", "province", "region", "prefecture", "county"]) {
        return Some((AutocompleteToken::AddressLevel1, 0.78));
    }
    if contains_any(corpus, &["country", "nation"]) {
        return Some((AutocompleteToken::CountryName, 0.80));
    }
    if contains_any(corpus, &["first_name", "firstname", "first-name", "fname", "given_name", "givenname", "first name"]) {
        return Some((AutocompleteToken::GivenName, 0.85));
    }
    if contains_any(corpus, &["last_name", "lastname", "last-name", "lname", "surname", "family_name", "familyname", "last name"]) {
        return Some((AutocompleteToken::FamilyName, 0.85));
    }
    if contains_any(corpus, &["middle_name", "middlename", "mname", "middle name"]) {
        return Some((AutocompleteToken::AdditionalName, 0.82));
    }
    if contains_any(corpus, &["full_name", "fullname", "full-name", "full name", "your name"]) {
        return Some((AutocompleteToken::Name, 0.83));
    }
    if contains_any(corpus, &["company", "organization", "organisation", "employer"]) {
        return Some((AutocompleteToken::Organization, 0.78));
    }
    if contains_any(corpus, &["birthday", "birth_date", "birthdate", "dob", "date of birth"]) {
        return Some((AutocompleteToken::Bday, 0.80));
    }
    None
}

/// Stored personal/address profile for Android Autofill.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutofillProfile {
    pub id: String,
    pub label: String,
    pub full_name: String,
    pub given_name: String,
    pub additional_name: String,
    pub family_name: String,
    pub email: String,
    pub phone: String,
    pub organization: String,
    pub street_address: String,
    pub address_line2: String,
    pub city: String,
    pub state_region: String,
    pub postal_code: String,
    pub country_code: String,
    pub country_name: String,
    pub birthday_iso: String,
}

impl AutofillProfile {
    /// Resolves the best profile value for a given [`AutocompleteToken`].
    pub fn value_for_token(&self, token: AutocompleteToken) -> Option<String> {
        let raw = match token {
            AutocompleteToken::Name => {
                if !self.full_name.is_empty() {
                    self.full_name.clone()
                } else {
                    format!("{} {}", self.given_name, self.family_name)
                        .trim()
                        .to_string()
                }
            }
            AutocompleteToken::GivenName => {
                if !self.given_name.is_empty() {
                    self.given_name.clone()
                } else {
                    self.full_name
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_string()
                }
            }
            AutocompleteToken::AdditionalName => self.additional_name.clone(),
            AutocompleteToken::FamilyName => {
                if !self.family_name.is_empty() {
                    self.family_name.clone()
                } else {
                    self.full_name
                        .split_whitespace()
                        .last()
                        .unwrap_or_default()
                        .to_string()
                }
            }
            AutocompleteToken::Email => self.email.clone(),
            AutocompleteToken::Tel | AutocompleteToken::TelNational => self.phone.clone(),
            AutocompleteToken::Organization => self.organization.clone(),
            AutocompleteToken::StreetAddress | AutocompleteToken::AddressLine1 => {
                self.street_address.clone()
            }
            AutocompleteToken::AddressLine2 => self.address_line2.clone(),
            AutocompleteToken::AddressLevel2 => self.city.clone(),
            AutocompleteToken::AddressLevel1 => self.state_region.clone(),
            AutocompleteToken::PostalCode => self.postal_code.clone(),
            AutocompleteToken::Country => self.country_code.clone(),
            AutocompleteToken::CountryName => {
                if !self.country_name.is_empty() {
                    self.country_name.clone()
                } else {
                    self.country_code.clone()
                }
            }
            AutocompleteToken::Bday => self.birthday_iso.clone(),
            _ => String::new(),
        };
        if raw.is_empty() { None } else { Some(raw) }
    }
}

/// Stored payment card profile with Luhn validation & formatting support.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentCardProfile {
    pub id: String,
    pub nickname: String,
    pub cardholder_name: String,
    pub card_number_digits: String,
    pub exp_month: u8,
    pub exp_year: u16,
    pub csc: String,
    pub network: CardNetwork,
}

impl PaymentCardProfile {
    /// Creates a validated [`PaymentCardProfile`], returning an error if Luhn or expiry fails.
    pub fn new(
        id: impl Into<String>,
        cardholder_name: impl Into<String>,
        raw_number: &str,
        exp_month: u8,
        exp_year: u16,
        csc: impl Into<String>,
    ) -> Result<Self, &'static str> {
        if !luhn_validate(raw_number) {
            return Err("credit card number failed Luhn check");
        }
        if !(1..=12).contains(&exp_month) {
            return Err("invalid expiration month");
        }
        if !(2000..=2199).contains(&exp_year) {
            return Err("invalid expiration year");
        }
        let digits: String = raw_number.chars().filter(|c| c.is_ascii_digit()).collect();
        let network = CardNetwork::detect(&digits);
        let csc_str = csc.into();
        if !csc_str.is_empty()
            && (!csc_str.bytes().all(|b| b.is_ascii_digit())
                || csc_str.len() != network.expected_csc_len())
        {
            return Err("invalid card security code length");
        }
        let masked = mask_card_number(&digits);
        Ok(Self {
            id: id.into(),
            nickname: format!("{} {}", network.display_name(), masked),
            cardholder_name: cardholder_name.into(),
            card_number_digits: digits,
            exp_month,
            exp_year,
            csc: csc_str,
            network,
        })
    }

    /// Returns true if the card is expired relative to `(current_year, current_month)`.
    pub fn is_expired(&self, current_year: u16, current_month: u8) -> bool {
        self.exp_year < current_year
            || (self.exp_year == current_year && self.exp_month < current_month)
    }

    /// Resolves a payment token value, adapting format to `max_length` when provided.
    pub fn value_for_token(
        &self,
        token: AutocompleteToken,
        max_length: Option<usize>,
    ) -> Option<String> {
        match token {
            AutocompleteToken::CcName => {
                if self.cardholder_name.is_empty() {
                    None
                } else {
                    Some(self.cardholder_name.clone())
                }
            }
            AutocompleteToken::CcNumber => {
                let formatted = format_card_number(&self.card_number_digits);
                if max_length.map_or(true, |m| formatted.len() <= m) {
                    Some(formatted)
                } else {
                    Some(self.card_number_digits.clone())
                }
            }
            AutocompleteToken::CcExp => {
                let short = format!("{:02}/{:02}", self.exp_month, self.exp_year % 100);
                let long = format!("{:02}/{}", self.exp_month, self.exp_year);
                if max_length == Some(7) {
                    Some(long)
                } else {
                    Some(short)
                }
            }
            AutocompleteToken::CcExpMonth => Some(format!("{:02}", self.exp_month)),
            AutocompleteToken::CcExpYear => {
                if max_length == Some(2) {
                    Some(format!("{:02}", self.exp_year % 100))
                } else {
                    Some(format!("{}", self.exp_year))
                }
            }
            AutocompleteToken::CcCsc => {
                if self.csc.is_empty() {
                    None
                } else {
                    Some(self.csc.clone())
                }
            }
            AutocompleteToken::CcType => Some(self.network.display_name().to_string()),
            _ => None,
        }
    }
}

/// Saved username/password entry scoped to a normalized web origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedLoginProfile {
    pub id: String,
    pub origin: String,
    pub username: String,
    pub password: String,
    pub last_used_ms: u64,
}

/// Android `android.view.View.AUTOFILL_TYPE_*` constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidAutofillType {
    None = 0,
    Text = 1,
    Toggle = 2,
    List = 3,
    Date = 4,
}

/// Serializable model of Android's `android.view.ViewStructure` node tree
/// returned to Android's `AutofillManager` via `onProvideAutofillVirtualStructure`.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewStructureNode {
    pub autofill_id: u64,
    pub class_name: String,
    pub html_tag: String,
    pub web_scheme: Option<String>,
    pub web_domain: Option<String>,
    pub autofill_type: AndroidAutofillType,
    pub autofill_hints: Vec<String>,
    pub autofill_value: String,
    pub html_attributes: BTreeMap<String, String>,
    pub bounds: FieldRect,
    pub is_sensitive: bool,
    pub is_focused: bool,
    pub children: Vec<ViewStructureNode>,
}

impl ViewStructureNode {
    /// Exports this `ViewStructure` hierarchy as deterministic Android-compatible JSON.
    pub fn to_android_json(&self) -> String {
        let mut buf = JsonBuf::with_capacity(512);
        self.write_json(&mut buf);
        buf.into_string()
    }

    fn write_json(&self, buf: &mut JsonBuf) {
        buf.push_char('{');
        buf.push_kv_u64("autofillId", self.autofill_id, false);
        buf.push_kv_str("className", &self.class_name, true);
        buf.push_kv_str("htmlTag", &self.html_tag, true);
        buf.push_kv_opt_str("webScheme", self.web_scheme.as_deref(), true);
        buf.push_kv_opt_str("webDomain", self.web_domain.as_deref(), true);
        buf.push_kv_u64("autofillType", self.autofill_type as u64, true);
        buf.push_kv_bool("isSensitive", self.is_sensitive, true);
        buf.push_kv_bool("isFocused", self.is_focused, true);
        buf.push_kv_str("autofillValue", &self.autofill_value, true);

        buf.push_key("autofillHints", true);
        buf.push_char('[');
        for (i, h) in self.autofill_hints.iter().enumerate() {
            if i > 0 {
                buf.push_char(',');
            }
            buf.push_str_quoted(h);
        }
        buf.push_char(']');

        buf.push_key("bounds", true);
        buf.push_char('{');
        buf.push_kv_f64("x", self.bounds.x as f64, false);
        buf.push_kv_f64("y", self.bounds.y as f64, true);
        buf.push_kv_f64("width", self.bounds.width as f64, true);
        buf.push_kv_f64("height", self.bounds.height as f64, true);
        buf.push_char('}');

        buf.push_key("htmlAttributes", true);
        buf.push_char('{');
        for (i, (k, v)) in self.html_attributes.iter().enumerate() {
            buf.push_kv_str(k, v, i > 0);
        }
        buf.push_char('}');

        buf.push_key("children", true);
        buf.push_char('[');
        for (i, child) in self.children.iter().enumerate() {
            if i > 0 {
                buf.push_char(',');
            }
            child.write_json(buf);
        }
        buf.push_char(']');
        buf.push_char('}');
    }
}

/// Lifecycle state of an active Android Autofill session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutofillSessionState {
    Idle,
    Active,
    Filled,
    Committed,
    Cancelled,
}

/// Instruction emitted by [`AutofillEngine::fill_address_profile`] /
/// [`AutofillEngine::fill_payment_card`] / [`AutofillEngine::fill_login`] telling
/// the DOM layer which inputs to populate and which DOM events to fire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutofillFillInstruction {
    pub node_id: u64,
    pub token: AutocompleteToken,
    pub value: String,
    pub dispatch_input_event: bool,
    pub dispatch_change_event: bool,
}

/// Candidate data detected upon form submission for Android's "Save to Autofill?" prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutofillSaveCandidate {
    Login {
        origin: String,
        username: String,
        password: String,
    },
    PaymentCard {
        cardholder_name: String,
        card_number_digits: String,
        exp_month: u8,
        exp_year: u16,
    },
    Address {
        full_name: String,
        email: String,
        phone: String,
        street_address: String,
        postal_code: String,
    },
}

/// Parses an origin-bound WebOTP SMS message (WICG WebOTP spec, e.g.
/// `"Your code is 482910.\n\n@example.com #482910"`), verifying that the bound
/// host matches `expected_origin`.
pub fn parse_web_otp_sms(sms_body: &str, expected_origin: &str) -> Option<String> {
    let origin = ParsedOrigin::parse(expected_origin)?;
    for line in sms_body.lines().rev() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('@') {
            let mut parts = rest.split_whitespace();
            let host_part = parts.next()?.to_ascii_lowercase();
            let code_part = parts.next()?.strip_prefix('#')?;
            if host_part == origin.host
                && (4..=10).contains(&code_part.len())
                && code_part.bytes().all(|b| b.is_ascii_alphanumeric())
            {
                return Some(code_part.to_string());
            }
        }
    }
    None
}

/// Active Android Autofill session state.
#[derive(Debug, Clone)]
pub struct AutofillSession {
    pub session_id: u64,
    pub origin: String,
    pub state: AutofillSessionState,
    pub focused_node_id: Option<u64>,
    pub fields: Vec<FormFieldDescriptor>,
    pub classifications: Vec<FieldClassification>,
}

/// Android Autofill coordinator managing field classification, `ViewStructure`
/// generation, profile/card/login filling, WebOTP parsing, and save-prompt detection.
#[derive(Debug)]
pub struct AutofillEngine {
    pub classifier: AutofillFieldClassifier,
    profiles: Vec<AutofillProfile>,
    cards: Vec<PaymentCardProfile>,
    logins: Vec<SavedLoginProfile>,
    active_session: Option<AutofillSession>,
    next_session_id: u64,
    total_fills: u64,
    total_commits: u64,
}

impl Default for AutofillEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AutofillEngine {
    /// Creates a new empty [`AutofillEngine`].
    pub fn new() -> Self {
        Self {
            classifier: AutofillFieldClassifier::new(),
            profiles: Vec::new(),
            cards: Vec::new(),
            logins: Vec::new(),
            active_session: None,
            next_session_id: 1,
            total_fills: 0,
            total_commits: 0,
        }
    }

    /// Registers or replaces an address/identity [`AutofillProfile`].
    pub fn upsert_profile(&mut self, profile: AutofillProfile) {
        if let Some(existing) = self.profiles.iter_mut().find(|p| p.id == profile.id) {
            *existing = profile;
        } else {
            self.profiles.push(profile);
        }
    }

    /// Registers or replaces a validated [`PaymentCardProfile`].
    pub fn upsert_card(&mut self, card: PaymentCardProfile) {
        if let Some(existing) = self.cards.iter_mut().find(|c| c.id == card.id) {
            *existing = card;
        } else {
            self.cards.push(card);
        }
    }

    /// Registers or replaces a [`SavedLoginProfile`] for a normalized origin.
    pub fn upsert_login(&mut self, mut login: SavedLoginProfile) {
        login.origin = normalize_origin(&login.origin);
        if let Some(existing) = self
            .logins
            .iter_mut()
            .find(|l| l.origin == login.origin && l.username == login.username)
        {
            *existing = login;
        } else {
            self.logins.push(login);
        }
    }

    /// Returns all saved address profiles.
    pub fn profiles(&self) -> &[AutofillProfile] {
        &self.profiles
    }

    /// Returns all saved payment cards.
    pub fn cards(&self) -> &[PaymentCardProfile] {
        &self.cards
    }

    /// Returns all saved logins matching `origin`.
    pub fn logins_for_origin(&self, origin: &str) -> Vec<&SavedLoginProfile> {
        let norm = normalize_origin(origin);
        self.logins.iter().filter(|l| l.origin == norm).collect()
    }

    /// Starts a new autofill session for a page's form fields and returns the session ID.
    pub fn begin_session(
        &mut self,
        origin: &str,
        fields: Vec<FormFieldDescriptor>,
        focused_node_id: Option<u64>,
    ) -> u64 {
        let session_id = self.next_session_id;
        self.next_session_id += 1;
        let classifications = self.classifier.classify_form(&fields);
        self.active_session = Some(AutofillSession {
            session_id,
            origin: normalize_origin(origin),
            state: AutofillSessionState::Active,
            focused_node_id,
            fields,
            classifications,
        });
        session_id
    }

    /// Returns the currently active [`AutofillSession`], if any.
    pub fn active_session(&self) -> Option<&AutofillSession> {
        self.active_session.as_ref()
    }

    /// Cancels and clears the current autofill session (e.g., on navigation).
    pub fn cancel_session(&mut self) {
        if let Some(mut s) = self.active_session.take() {
            s.state = AutofillSessionState::Cancelled;
        }
    }

    /// Builds an Android `ViewStructure` virtual hierarchy for `origin` and `fields`.
    pub fn build_view_structure(
        &self,
        origin: &str,
        fields: &[FormFieldDescriptor],
        focused_node_id: Option<u64>,
    ) -> ViewStructureNode {
        let parsed_origin = ParsedOrigin::parse(origin);
        let classifications = self.classifier.classify_form(fields);

        let mut children = Vec::with_capacity(fields.len());
        for (field, cls) in fields.iter().zip(classifications.iter()) {
            let mut hints = Vec::new();
            if let Some(h) = cls.token.android_autofill_hint() {
                hints.push(h.to_string());
            }
            if cls.webauthn_conditional && !hints.iter().any(|h| h == "webauthn") {
                hints.push("webauthn".to_string());
            }
            let autofill_type = match field.tag_name.to_ascii_lowercase().as_str() {
                "select" => AndroidAutofillType::List,
                _ => match field.input_type.to_ascii_lowercase().as_str() {
                    "checkbox" | "radio" => AndroidAutofillType::Toggle,
                    "date" => AndroidAutofillType::Date,
                    "hidden" | "submit" | "button" | "reset" => AndroidAutofillType::None,
                    _ => AndroidAutofillType::Text,
                },
            };

            let mut attrs = BTreeMap::new();
            if !field.input_type.is_empty() {
                attrs.insert("type".to_string(), field.input_type.clone());
            }
            if !field.name.is_empty() {
                attrs.insert("name".to_string(), field.name.clone());
            }
            if !field.id.is_empty() {
                attrs.insert("id".to_string(), field.id.clone());
            }
            if !field.autocomplete.is_empty() {
                attrs.insert("autocomplete".to_string(), field.autocomplete.clone());
            }
            if !field.placeholder.is_empty() {
                attrs.insert("placeholder".to_string(), field.placeholder.clone());
            }

            let class_name = match autofill_type {
                AndroidAutofillType::List => "android.widget.Spinner",
                AndroidAutofillType::Toggle => "android.widget.CheckBox",
                _ => "android.widget.EditText",
            };

            children.push(ViewStructureNode {
                autofill_id: field.node_id,
                class_name: class_name.to_string(),
                html_tag: if field.tag_name.is_empty() {
                    "input".to_string()
                } else {
                    field.tag_name.to_ascii_lowercase()
                },
                web_scheme: parsed_origin.as_ref().map(|o| o.scheme.clone()),
                web_domain: parsed_origin.as_ref().map(|o| o.host.clone()),
                autofill_type,
                autofill_hints: hints,
                autofill_value: if cls.token.is_sensitive() {
                    String::new()
                } else {
                    field.value.clone()
                },
                html_attributes: attrs,
                bounds: field.bounds,
                is_sensitive: cls.token.is_sensitive(),
                is_focused: focused_node_id == Some(field.node_id),
                children: Vec::new(),
            });
        }

        ViewStructureNode {
            autofill_id: 0,
            class_name: "android.webkit.WebView".to_string(),
            html_tag: "document".to_string(),
            web_scheme: parsed_origin.as_ref().map(|o| o.scheme.clone()),
            web_domain: parsed_origin.as_ref().map(|o| o.host.clone()),
            autofill_type: AndroidAutofillType::None,
            autofill_hints: Vec::new(),
            autofill_value: String::new(),
            html_attributes: BTreeMap::new(),
            bounds: FieldRect::default(),
            is_sensitive: false,
            is_focused: false,
            children,
        }
    }

    /// Generates fill instructions for the active session using a stored address profile.
    pub fn fill_address_profile(&mut self, profile_id: &str) -> Vec<AutofillFillInstruction> {
        let Some(profile) = self.profiles.iter().find(|p| p.id == profile_id).cloned() else {
            return Vec::new();
        };
        let Some(session) = self.active_session.as_mut() else {
            return Vec::new();
        };

        let mut instructions = Vec::new();
        for (field, cls) in session.fields.iter_mut().zip(session.classifications.iter()) {
            if field.is_readonly || field.is_disabled || !field.is_visible {
                continue;
            }
            if !cls.token.is_address_or_identity_field() {
                continue;
            }
            if let Some(val) = profile.value_for_token(cls.token) {
                field.value = val.clone();
                instructions.push(AutofillFillInstruction {
                    node_id: field.node_id,
                    token: cls.token,
                    value: val,
                    dispatch_input_event: true,
                    dispatch_change_event: true,
                });
            }
        }
        if !instructions.is_empty() {
            session.state = AutofillSessionState::Filled;
            self.total_fills += 1;
        }
        instructions
    }

    /// Generates fill instructions for the active session using a stored payment card.
    pub fn fill_payment_card(
        &mut self,
        card_id: &str,
        current_year: u16,
        current_month: u8,
    ) -> Result<Vec<AutofillFillInstruction>, &'static str> {
        let card = self
            .cards
            .iter()
            .find(|c| c.id == card_id)
            .cloned()
            .ok_or("payment card not found")?;
        if card.is_expired(current_year, current_month) {
            return Err("payment card is expired");
        }
        let session = self
            .active_session
            .as_mut()
            .ok_or("no active autofill session")?;

        let mut instructions = Vec::new();
        for (field, cls) in session.fields.iter_mut().zip(session.classifications.iter()) {
            if field.is_readonly || field.is_disabled || !field.is_visible {
                continue;
            }
            if !cls.token.is_payment_field() {
                continue;
            }
            if let Some(val) = card.value_for_token(cls.token, field.max_length) {
                field.value = val.clone();
                instructions.push(AutofillFillInstruction {
                    node_id: field.node_id,
                    token: cls.token,
                    value: val,
                    dispatch_input_event: true,
                    dispatch_change_event: true,
                });
            }
        }
        if !instructions.is_empty() {
            session.state = AutofillSessionState::Filled;
            self.total_fills += 1;
        }
        Ok(instructions)
    }

    /// Generates fill instructions for a login form, strictly enforcing origin matching.
    pub fn fill_login(&mut self, login_id: &str) -> Result<Vec<AutofillFillInstruction>, &'static str> {
        let login = self
            .logins
            .iter()
            .find(|l| l.id == login_id)
            .cloned()
            .ok_or("login credential not found")?;
        let session = self
            .active_session
            .as_mut()
            .ok_or("no active autofill session")?;
        if session.origin != login.origin {
            return Err("origin mismatch: refusing to autofill credentials cross-origin");
        }

        let mut instructions = Vec::new();
        for (field, cls) in session.fields.iter_mut().zip(session.classifications.iter()) {
            if field.is_readonly || field.is_disabled || !field.is_visible {
                continue;
            }
            let val = match cls.token {
                AutocompleteToken::Username | AutocompleteToken::Email => Some(login.username.clone()),
                AutocompleteToken::CurrentPassword => Some(login.password.clone()),
                _ => None,
            };
            if let Some(v) = val {
                field.value = v.clone();
                instructions.push(AutofillFillInstruction {
                    node_id: field.node_id,
                    token: cls.token,
                    value: v,
                    dispatch_input_event: true,
                    dispatch_change_event: true,
                });
            }
        }
        if !instructions.is_empty() {
            session.state = AutofillSessionState::Filled;
            self.total_fills += 1;
        }
        Ok(instructions)
    }

    /// Inspects submitted form fields and returns any save-prompt candidates
    /// (new/updated login, validated payment card, or address profile).
    pub fn commit_form_submission(
        &mut self,
        origin: &str,
        submitted_fields: &[FormFieldDescriptor],
    ) -> Vec<AutofillSaveCandidate> {
        let norm_origin = normalize_origin(origin);
        let classifications = self.classifier.classify_form(submitted_fields);
        let mut candidates = Vec::new();

        let mut username = String::new();
        let mut password = String::new();
        let mut cc_name = String::new();
        let mut cc_num = String::new();
        let mut cc_exp_str = String::new();
        let mut cc_exp_m: Option<u8> = None;
        let mut cc_exp_y: Option<u16> = None;
        let mut full_name = String::new();
        let mut email = String::new();
        let mut phone = String::new();
        let mut street = String::new();
        let mut postal = String::new();

        for (field, cls) in submitted_fields.iter().zip(classifications.iter()) {
            let v = field.value.trim();
            if v.is_empty() {
                continue;
            }
            match cls.token {
                AutocompleteToken::Username => username = v.to_string(),
                AutocompleteToken::Email => {
                    email = v.to_string();
                    if username.is_empty() {
                        username = v.to_string();
                    }
                }
                AutocompleteToken::CurrentPassword | AutocompleteToken::NewPassword => {
                    password = v.to_string();
                }
                AutocompleteToken::CcName => cc_name = v.to_string(),
                AutocompleteToken::CcNumber => cc_num = v.to_string(),
                AutocompleteToken::CcExp => cc_exp_str = v.to_string(),
                AutocompleteToken::CcExpMonth => cc_exp_m = v.parse().ok(),
                AutocompleteToken::CcExpYear => {
                    if let Ok(mut y) = v.parse::<u16>() {
                        if y < 100 {
                            y += 2000;
                        }
                        cc_exp_y = Some(y);
                    }
                }
                AutocompleteToken::Name => full_name = v.to_string(),
                AutocompleteToken::Tel => phone = v.to_string(),
                AutocompleteToken::StreetAddress | AutocompleteToken::AddressLine1 => {
                    street = v.to_string();
                }
                AutocompleteToken::PostalCode => postal = v.to_string(),
                _ => {}
            }
        }

        if !username.is_empty() && !password.is_empty() {
            let already_exact = self
                .logins
                .iter()
                .any(|l| l.origin == norm_origin && l.username == username && l.password == password);
            if !already_exact {
                candidates.push(AutofillSaveCandidate::Login {
                    origin: norm_origin,
                    username,
                    password,
                });
            }
        }

        if !cc_num.is_empty() && luhn_validate(&cc_num) {
            let expiry = if !cc_exp_str.is_empty() {
                parse_card_expiry(&cc_exp_str)
            } else {
                cc_exp_m.zip(cc_exp_y)
            };
            if let Some((exp_month, exp_year)) = expiry {
                let digits: String = cc_num.chars().filter(|c| c.is_ascii_digit()).collect();
                let exists = self.cards.iter().any(|c| c.card_number_digits == digits);
                if !exists {
                    candidates.push(AutofillSaveCandidate::PaymentCard {
                        cardholder_name: cc_name,
                        card_number_digits: digits,
                        exp_month,
                        exp_year,
                    });
                }
            }
        }

        if !street.is_empty() && (!postal.is_empty() || !full_name.is_empty()) {
            candidates.push(AutofillSaveCandidate::Address {
                full_name,
                email,
                phone,
                street_address: street,
                postal_code: postal,
            });
        }

        if let Some(session) = self.active_session.as_mut() {
            session.state = AutofillSessionState::Committed;
        }
        self.total_commits += 1;
        candidates
    }

    /// Returns total completed autofill operations.
    pub fn total_fills(&self) -> u64 {
        self.total_fills
    }

    /// Returns total committed form submissions.
    pub fn total_commits(&self) -> u64 {
        self.total_commits
    }
}

// ============================================================================
// Section 2: Credential Manager & FIDO2 / WebAuthn Passkeys (I-06..I-08, K-03..K-05)
// ============================================================================

/// COSE cryptographic algorithm identifiers (IANA COSE Algorithms registry)
/// supported by WebAuthn Level 2/3 & Android Credential Manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoseAlgorithm {
    /// ECDSA w/ SHA-256 on P-256 (`-7`), mandatory baseline for Passkeys.
    Es256,
    /// EdDSA (`-8`), e.g. Ed25519.
    EdDsa,
    /// ECDSA w/ SHA-384 on P-384 (`-35`).
    Es384,
    /// ECDSA w/ SHA-512 on P-521 (`-36`).
    Es512,
    /// RSASSA-PSS w/ SHA-256 (`-37`).
    Ps256,
    /// RSASSA-PKCS1-v1_5 w/ SHA-256 (`-257`).
    Rs256,
}

impl CoseAlgorithm {
    /// Converts a COSE integer identifier to [`CoseAlgorithm`].
    pub fn from_cose_id(id: i64) -> Option<Self> {
        match id {
            -7 => Some(Self::Es256),
            -8 => Some(Self::EdDsa),
            -35 => Some(Self::Es384),
            -36 => Some(Self::Es512),
            -37 => Some(Self::Ps256),
            -257 => Some(Self::Rs256),
            _ => None,
        }
    }

    /// Returns the IANA COSE numeric identifier.
    pub fn cose_id(self) -> i64 {
        match self {
            Self::Es256 => -7,
            Self::EdDsa => -8,
            Self::Es384 => -35,
            Self::Es512 => -36,
            Self::Ps256 => -37,
            Self::Rs256 => -257,
        }
    }
}

/// WebAuthn authenticator attachment modality.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthenticatorAttachment {
    Platform,
    CrossPlatform,
}

impl AuthenticatorAttachment {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Platform => "platform",
            Self::CrossPlatform => "cross-platform",
        }
    }
}

/// WebAuthn discoverable credential (resident key) requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResidentKeyRequirement {
    Discouraged,
    Preferred,
    Required,
}

impl ResidentKeyRequirement {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discouraged => "discouraged",
            Self::Preferred => "preferred",
            Self::Required => "required",
        }
    }
}

/// WebAuthn user verification (biometric / PIN) requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserVerificationRequirement {
    Required,
    Preferred,
    Discouraged,
}

impl UserVerificationRequirement {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Preferred => "preferred",
            Self::Discouraged => "discouraged",
        }
    }
}

/// WebAuthn attestation conveyance preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttestationConveyance {
    None,
    Indirect,
    Direct,
    Enterprise,
}

impl AttestationConveyance {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Indirect => "indirect",
            Self::Direct => "direct",
            Self::Enterprise => "enterprise",
        }
    }
}

/// WebAuthn authenticator transport hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthenticatorTransport {
    Internal,
    Hybrid,
    Usb,
    Nfc,
    Ble,
    SmartCard,
}

impl AuthenticatorTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::Hybrid => "hybrid",
            Self::Usb => "usb",
            Self::Nfc => "nfc",
            Self::Ble => "ble",
            Self::SmartCard => "smart-card",
        }
    }
}

/// Credential Management API mediation requirement (including Conditional UI / Autofill Passkeys).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediationRequirement {
    Silent,
    Optional,
    Conditional,
    Required,
}

impl MediationRequirement {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Silent => "silent",
            Self::Optional => "optional",
            Self::Conditional => "conditional",
            Self::Required => "required",
        }
    }
}

/// Detailed WebAuthn / Credential Manager error taxonomy mapped to DOMException names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebAuthnError {
    SecurityError(String),
    NotAllowedError(String),
    InvalidStateError(String),
    NotSupportedError(String),
    AbortError(String),
    MalformedClientData(String),
    MalformedAuthenticatorData(String),
    InvalidCoseKey(String),
    ChallengeMismatch,
    OriginMismatch,
    TypeMismatch,
    RpIdHashMismatch,
    UserPresenceRequired,
    UserVerificationRequired,
    BackupStateInvariantViolated,
    SignCountRegression { stored: u32, received: u32 },
    CredentialNotFound,
    CeremonyNotFound,
    CeremonyExpired,
}

impl WebAuthnError {
    /// Returns the W3C DOMException error name for JS Promise rejection.
    pub fn dom_exception_name(&self) -> &'static str {
        match self {
            Self::SecurityError(_) | Self::OriginMismatch | Self::RpIdHashMismatch => {
                "SecurityError"
            }
            Self::InvalidStateError(_) => "InvalidStateError",
            Self::NotSupportedError(_) => "NotSupportedError",
            Self::AbortError(_) => "AbortError",
            _ => "NotAllowedError",
        }
    }
}

impl fmt::Display for WebAuthnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SecurityError(m) => write!(f, "SecurityError: {m}"),
            Self::NotAllowedError(m) => write!(f, "NotAllowedError: {m}"),
            Self::InvalidStateError(m) => write!(f, "InvalidStateError: {m}"),
            Self::NotSupportedError(m) => write!(f, "NotSupportedError: {m}"),
            Self::AbortError(m) => write!(f, "AbortError: {m}"),
            Self::MalformedClientData(m) => write!(f, "MalformedClientData: {m}"),
            Self::MalformedAuthenticatorData(m) => write!(f, "MalformedAuthenticatorData: {m}"),
            Self::InvalidCoseKey(m) => write!(f, "InvalidCoseKey: {m}"),
            Self::ChallengeMismatch => write!(f, "WebAuthn challenge mismatch"),
            Self::OriginMismatch => write!(f, "WebAuthn origin mismatch"),
            Self::TypeMismatch => write!(f, "WebAuthn clientDataJSON type mismatch"),
            Self::RpIdHashMismatch => write!(f, "WebAuthn authenticatorData rpIdHash mismatch"),
            Self::UserPresenceRequired => write!(f, "WebAuthn UP (User Presence) flag not set"),
            Self::UserVerificationRequired => {
                write!(f, "WebAuthn UV (User Verification) flag required but not set")
            }
            Self::BackupStateInvariantViolated => {
                write!(f, "WebAuthn BS flag set without BE flag (Level 3 invariant)")
            }
            Self::SignCountRegression { stored, received } => write!(
                f,
                "WebAuthn signCount regression detected (stored={stored}, received={received})"
            ),
            Self::CredentialNotFound => write!(f, "No matching passkey credential found"),
            Self::CeremonyNotFound => write!(f, "Unknown WebAuthn ceremony ID"),
            Self::CeremonyExpired => write!(f, "WebAuthn ceremony timed out"),
        }
    }
}

/// Verifies that `rp_id` is a valid Relying Party identifier for `caller_origin`
/// per W3C WebAuthn Level 2/3 §5.1 / §7.1.
///
/// Rules enforced:
/// 1. `caller_origin` must be a valid secure context (`https://`, or loopback `http://localhost` / `127.0.0.1` / `[::1]`).
/// 2. `rp_id` must be non-empty, ASCII hostname-valid, and not a public suffix (eTLD).
/// 3. If `caller_origin` is an IP literal, `rp_id` must equal it exactly.
/// 4. Otherwise `rp_id` must equal `caller_origin.host` or be a dot-boundary registrable suffix of it.
pub fn verify_rp_id_for_origin(caller_origin: &str, rp_id: &str) -> Result<String, WebAuthnError> {
    let origin = ParsedOrigin::parse(caller_origin)
        .ok_or_else(|| WebAuthnError::SecurityError("invalid caller origin".to_string()))?;
    if !origin.is_secure_context() {
        return Err(WebAuthnError::SecurityError(
            "WebAuthn requires a secure context (HTTPS or localhost)".to_string(),
        ));
    }

    let normalized_rp = rp_id.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized_rp.is_empty()
        || normalized_rp.contains('/')
        || normalized_rp.contains(':')
        || normalized_rp.contains(char::is_whitespace)
    {
        return Err(WebAuthnError::SecurityError(
            "RP ID must be a valid bare domain without scheme or port".to_string(),
        ));
    }

    if origin.is_ip_literal {
        if normalized_rp == origin.host {
            return Ok(normalized_rp);
        }
        return Err(WebAuthnError::SecurityError(
            "IP literal origin cannot use a different RP ID".to_string(),
        ));
    }

    if is_public_suffix(&normalized_rp) {
        return Err(WebAuthnError::SecurityError(format!(
            "RP ID '{normalized_rp}' is a public suffix and cannot be claimed"
        )));
    }

    if normalized_rp == origin.host {
        return Ok(normalized_rp);
    }

    // Must be a dot-boundary suffix: e.g. origin "login.example.com", rp_id "example.com".
    let suffix = format!(".{normalized_rp}");
    if origin.host.ends_with(&suffix) {
        Ok(normalized_rp)
    } else {
        Err(WebAuthnError::SecurityError(format!(
            "RP ID '{normalized_rp}' is not a registrable domain suffix of '{}'",
            origin.host
        )))
    }
}

/// Parsed COSE public key extracted from WebAuthn `attestedCredentialData`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCoseKey {
    pub kty: i64,
    pub alg: CoseAlgorithm,
    pub crv: Option<i64>,
    pub x: Vec<u8>,
    pub y: Vec<u8>,
    pub raw_cbor: Vec<u8>,
}

/// Encodes an EC2 P-256 (`ES256`, `alg = -7`, `kty = 2`, `crv = 1`) COSE_Key map in canonical CBOR.
pub fn encode_es256_cose_key(x: &[u8; 32], y: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(77);
    // Map with 5 pairs: {1: 2, 3: -7, -1: 1, -2: bstr(32), -3: bstr(32)}
    out.push(0xA5);
    // 1: 2 (kty = EC2)
    out.push(0x01);
    out.push(0x02);
    // 3: -7 (alg = ES256 -> negative int 0x20 | 6 = 0x26)
    out.push(0x03);
    out.push(0x26);
    // -1: 1 (crv = P-256 -> negative int 0x20 | 0 = 0x20)
    out.push(0x20);
    out.push(0x01);
    // -2: bstr(32) x
    out.push(0x21);
    out.push(0x58);
    out.push(32);
    out.extend_from_slice(x);
    // -3: bstr(32) y
    out.push(0x22);
    out.push(0x58);
    out.push(32);
    out.extend_from_slice(y);
    out
}

/// Minimal safe CBOR cursor for parsing WebAuthn COSE_Key maps without unsafe code.
struct CborCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> CborCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_byte(&mut self) -> Result<u8, WebAuthnError> {
        let b = *self
            .data
            .get(self.pos)
            .ok_or_else(|| WebAuthnError::InvalidCoseKey("unexpected EOF in CBOR".to_string()))?;
        self.pos += 1;
        Ok(b)
    }

    fn read_uint_arg(&mut self, ai: u8) -> Result<u64, WebAuthnError> {
        match ai {
            0..=23 => Ok(ai as u64),
            24 => Ok(self.read_byte()? as u64),
            25 => {
                let b0 = self.read_byte()?;
                let b1 = self.read_byte()?;
                Ok(u16::from_be_bytes([b0, b1]) as u64)
            }
            26 => {
                let b0 = self.read_byte()?;
                let b1 = self.read_byte()?;
                let b2 = self.read_byte()?;
                let b3 = self.read_byte()?;
                Ok(u32::from_be_bytes([b0, b1, b2, b3]) as u64)
            }
            _ => Err(WebAuthnError::InvalidCoseKey(
                "unsupported CBOR additional info".to_string(),
            )),
        }
    }

    fn read_int(&mut self) -> Result<i64, WebAuthnError> {
        let head = self.read_byte()?;
        let major = head >> 5;
        let ai = head & 0x1F;
        let val = self.read_uint_arg(ai)?;
        match major {
            0 => Ok(val as i64),
            1 => Ok(-1 - (val as i64)),
            _ => Err(WebAuthnError::InvalidCoseKey(
                "expected CBOR integer".to_string(),
            )),
        }
    }

    fn read_bytes(&mut self) -> Result<Vec<u8>, WebAuthnError> {
        let head = self.read_byte()?;
        let major = head >> 5;
        let ai = head & 0x1F;
        if major != 2 {
            return Err(WebAuthnError::InvalidCoseKey(
                "expected CBOR byte string".to_string(),
            ));
        }
        let len = self.read_uint_arg(ai)? as usize;
        if self.pos + len > self.data.len() {
            return Err(WebAuthnError::InvalidCoseKey(
                "CBOR byte string truncated".to_string(),
            ));
        }
        let slice = self.data[self.pos..self.pos + len].to_vec();
        self.pos += len;
        Ok(slice)
    }

    fn skip_item(&mut self) -> Result<(), WebAuthnError> {
        let head = self.read_byte()?;
        let major = head >> 5;
        let ai = head & 0x1F;
        let arg = self.read_uint_arg(ai)? as usize;
        match major {
            0 | 1 | 7 => Ok(()),
            2 | 3 => {
                if self.pos + arg > self.data.len() {
                    return Err(WebAuthnError::InvalidCoseKey("CBOR item truncated".to_string()));
                }
                self.pos += arg;
                Ok(())
            }
            4 => {
                for _ in 0..arg {
                    self.skip_item()?;
                }
                Ok(())
            }
            5 => {
                for _ in 0..arg {
                    self.skip_item()?;
                    self.skip_item()?;
                }
                Ok(())
            }
            _ => Err(WebAuthnError::InvalidCoseKey(
                "unsupported CBOR major type".to_string(),
            )),
        }
    }
}

/// Parses a CBOR-encoded COSE_Key from `data` and returns `(ParsedCoseKey, bytes_consumed)`.
pub fn parse_cose_public_key(data: &[u8]) -> Result<(ParsedCoseKey, usize), WebAuthnError> {
    let mut cur = CborCursor::new(data);
    let head = cur.read_byte()?;
    if (head >> 5) != 5 {
        return Err(WebAuthnError::InvalidCoseKey(
            "COSE_Key must be a CBOR map".to_string(),
        ));
    }
    let pairs = cur.read_uint_arg(head & 0x1F)?;
    let mut kty: Option<i64> = None;
    let mut alg: Option<CoseAlgorithm> = None;
    let mut crv: Option<i64> = None;
    let mut x = Vec::new();
    let mut y = Vec::new();

    for _ in 0..pairs {
        let key = cur.read_int()?;
        match key {
            1 => kty = Some(cur.read_int()?),
            3 => {
                let alg_id = cur.read_int()?;
                alg = Some(CoseAlgorithm::from_cose_id(alg_id).ok_or_else(|| {
                    WebAuthnError::NotSupportedError(format!("unsupported COSE alg {alg_id}"))
                })?);
            }
            -1 => crv = Some(cur.read_int()?),
            -2 => x = cur.read_bytes()?,
            -3 => y = cur.read_bytes()?,
            _ => cur.skip_item()?,
        }
    }

    let kty = kty.ok_or_else(|| WebAuthnError::InvalidCoseKey("missing kty".to_string()))?;
    let alg = alg.ok_or_else(|| WebAuthnError::InvalidCoseKey("missing alg".to_string()))?;
    let consumed = cur.pos;
    Ok((
        ParsedCoseKey {
            kty,
            alg,
            crv,
            x,
            y,
            raw_cbor: data[..consumed].to_vec(),
        },
        consumed,
    ))
}

/// Parsed WebAuthn `CollectedClientData` JSON structure (W3C WebAuthn §5.8.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedClientData {
    pub ceremony_type: String,
    pub challenge: String,
    pub origin: String,
    pub cross_origin: bool,
    pub client_data_hash: [u8; 32],
}

/// Extracts a string value for `"key"` from a flat JSON object (`clientDataJSON`).
fn extract_json_string_field(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let start = json.find(&needle)? + needle.len();
    let rest = json[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => {
                let esc = chars.next()?;
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    _ => out.push(esc),
                }
            }
            c => out.push(c),
        }
    }
    None
}

/// Extracts a boolean value for `"key"` from a flat JSON object (`clientDataJSON`).
fn extract_json_bool_field(json: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\"");
    let start = json.find(&needle)? + needle.len();
    let rest = json[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

/// Parses and verifies `clientDataJSON` bytes against the expected ceremony type
/// (`"webauthn.create"` or `"webauthn.get"`), expected challenge bytes, and expected origin.
pub fn parse_and_verify_client_data(
    client_data_json: &[u8],
    expected_type: &str,
    expected_challenge: &[u8],
    expected_origin: &str,
    allow_cross_origin: bool,
) -> Result<ParsedClientData, WebAuthnError> {
    let text = std::str::from_utf8(client_data_json)
        .map_err(|_| WebAuthnError::MalformedClientData("clientDataJSON is not UTF-8".to_string()))?;
    let trimmed = text.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return Err(WebAuthnError::MalformedClientData(
            "clientDataJSON must be a JSON object".to_string(),
        ));
    }

    let ceremony_type = extract_json_string_field(trimmed, "type")
        .ok_or_else(|| WebAuthnError::MalformedClientData("missing 'type'".to_string()))?;
    let challenge = extract_json_string_field(trimmed, "challenge")
        .ok_or_else(|| WebAuthnError::MalformedClientData("missing 'challenge'".to_string()))?;
    let origin = extract_json_string_field(trimmed, "origin")
        .ok_or_else(|| WebAuthnError::MalformedClientData("missing 'origin'".to_string()))?;
    let cross_origin = extract_json_bool_field(trimmed, "crossOrigin").unwrap_or(false);

    if ceremony_type != expected_type {
        return Err(WebAuthnError::TypeMismatch);
    }

    let decoded_challenge = base64url_decode(&challenge)
        .map_err(|_| WebAuthnError::MalformedClientData("invalid challenge base64url".to_string()))?;
    if !constant_time_eq(&decoded_challenge, expected_challenge) {
        return Err(WebAuthnError::ChallengeMismatch);
    }

    if normalize_origin(&origin) != normalize_origin(expected_origin) {
        return Err(WebAuthnError::OriginMismatch);
    }

    if cross_origin && !allow_cross_origin {
        return Err(WebAuthnError::SecurityError(
            "crossOrigin WebAuthn ceremony rejected by policy".to_string(),
        ));
    }

    Ok(ParsedClientData {
        ceremony_type,
        challenge,
        origin,
        cross_origin,
        client_data_hash: sha256(client_data_json),
    })
}

/// Bitfield flags from byte 32 of WebAuthn `authenticatorData` (W3C WebAuthn §6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthenticatorDataFlags(pub u8);

impl AuthenticatorDataFlags {
    pub const UP: u8 = 0x01;
    pub const UV: u8 = 0x04;
    pub const BE: u8 = 0x08;
    pub const BS: u8 = 0x10;
    pub const AT: u8 = 0x40;
    pub const ED: u8 = 0x80;

    pub fn user_present(self) -> bool {
        (self.0 & Self::UP) != 0
    }
    pub fn user_verified(self) -> bool {
        (self.0 & Self::UV) != 0
    }
    pub fn backup_eligible(self) -> bool {
        (self.0 & Self::BE) != 0
    }
    pub fn backup_state(self) -> bool {
        (self.0 & Self::BS) != 0
    }
    pub fn has_attested_credential_data(self) -> bool {
        (self.0 & Self::AT) != 0
    }
    pub fn has_extension_data(self) -> bool {
        (self.0 & Self::ED) != 0
    }
}

/// Attested credential data embedded in registration `authenticatorData`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttestedCredentialData {
    pub aaguid: [u8; 16],
    pub credential_id: Vec<u8>,
    pub public_key: ParsedCoseKey,
}

/// Parsed binary WebAuthn `authenticatorData` (W3C WebAuthn §6.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAuthenticatorData {
    pub rp_id_hash: [u8; 32],
    pub flags: AuthenticatorDataFlags,
    pub sign_count: u32,
    pub attested_credential: Option<AttestedCredentialData>,
    pub has_extensions: bool,
}

/// Parses raw `authenticatorData` bytes and verifies `rpIdHash`, flags, and WebAuthn Level 3
/// backup state invariants.
pub fn parse_and_verify_authenticator_data(
    auth_data: &[u8],
    expected_rp_id: &str,
    require_user_verification: bool,
    require_attested_credential: bool,
) -> Result<ParsedAuthenticatorData, WebAuthnError> {
    if auth_data.len() < 37 {
        return Err(WebAuthnError::MalformedAuthenticatorData(
            "authenticatorData shorter than 37 bytes".to_string(),
        ));
    }

    let mut rp_id_hash = [0u8; 32];
    rp_id_hash.copy_from_slice(&auth_data[..32]);
    let expected_hash = sha256(expected_rp_id.as_bytes());
    if !constant_time_eq(&rp_id_hash, &expected_hash) {
        return Err(WebAuthnError::RpIdHashMismatch);
    }

    let flags = AuthenticatorDataFlags(auth_data[32]);
    if !flags.user_present() {
        return Err(WebAuthnError::UserPresenceRequired);
    }
    if require_user_verification && !flags.user_verified() {
        return Err(WebAuthnError::UserVerificationRequired);
    }
    if flags.backup_state() && !flags.backup_eligible() {
        return Err(WebAuthnError::BackupStateInvariantViolated);
    }

    let sign_count = u32::from_be_bytes([auth_data[33], auth_data[34], auth_data[35], auth_data[36]]);
    let mut offset = 37usize;

    let attested_credential = if flags.has_attested_credential_data() {
        if auth_data.len() < offset + 18 {
            return Err(WebAuthnError::MalformedAuthenticatorData(
                "truncated attestedCredentialData header".to_string(),
            ));
        }
        let mut aaguid = [0u8; 16];
        aaguid.copy_from_slice(&auth_data[offset..offset + 16]);
        offset += 16;

        let cred_len = u16::from_be_bytes([auth_data[offset], auth_data[offset + 1]]) as usize;
        offset += 2;
        if cred_len == 0 || auth_data.len() < offset + cred_len {
            return Err(WebAuthnError::MalformedAuthenticatorData(
                "invalid credentialId length".to_string(),
            ));
        }
        let credential_id = auth_data[offset..offset + cred_len].to_vec();
        offset += cred_len;

        let (public_key, consumed) = parse_cose_public_key(&auth_data[offset..])?;
        offset += consumed;

        Some(AttestedCredentialData {
            aaguid,
            credential_id,
            public_key,
        })
    } else {
        if require_attested_credential {
            return Err(WebAuthnError::MalformedAuthenticatorData(
                "registration authenticatorData missing AT flag".to_string(),
            ));
        }
        None
    };

    let has_extensions = flags.has_extension_data() && offset < auth_data.len();

    Ok(ParsedAuthenticatorData {
        rp_id_hash,
        flags,
        sign_count,
        attested_credential,
        has_extensions,
    })
}

/// Options for `navigator.credentials.create({ publicKey })`.
#[derive(Debug, Clone)]
pub struct PublicKeyCreationOptions {
    pub rp_id: String,
    pub rp_name: String,
    pub user_id: Vec<u8>,
    pub user_name: String,
    pub user_display_name: String,
    pub challenge: Vec<u8>,
    pub pub_key_cred_params: Vec<CoseAlgorithm>,
    pub timeout_ms: u64,
    pub exclude_credentials: Vec<Vec<u8>>,
    pub authenticator_attachment: Option<AuthenticatorAttachment>,
    pub resident_key: ResidentKeyRequirement,
    pub user_verification: UserVerificationRequirement,
    pub attestation: AttestationConveyance,
}

impl PublicKeyCreationOptions {
    /// Serializes this creation request into the JSON format expected by Android's
    /// `androidx.credentials.CreatePublicKeyCredentialRequest`.
    pub fn to_android_credential_manager_json(&self) -> String {
        let mut buf = JsonBuf::with_capacity(512);
        buf.push_char('{');
        buf.push_key("rp", false);
        buf.push_char('{');
        buf.push_kv_str("id", &self.rp_id, false);
        buf.push_kv_str("name", &self.rp_name, true);
        buf.push_char('}');

        buf.push_key("user", true);
        buf.push_char('{');
        buf.push_kv_str("id", &base64url_encode(&self.user_id), false);
        buf.push_kv_str("name", &self.user_name, true);
        buf.push_kv_str("displayName", &self.user_display_name, true);
        buf.push_char('}');

        buf.push_kv_str("challenge", &base64url_encode(&self.challenge), true);
        buf.push_kv_u64("timeout", self.timeout_ms, true);
        buf.push_kv_str("attestation", self.attestation.as_str(), true);

        buf.push_key("pubKeyCredParams", true);
        buf.push_char('[');
        for (i, alg) in self.pub_key_cred_params.iter().enumerate() {
            if i > 0 {
                buf.push_char(',');
            }
            buf.push_char('{');
            buf.push_kv_str("type", "public-key", false);
            buf.push_kv_i64("alg", alg.cose_id(), true);
            buf.push_char('}');
        }
        buf.push_char(']');

        buf.push_key("authenticatorSelection", true);
        buf.push_char('{');
        buf.push_kv_str("residentKey", self.resident_key.as_str(), false);
        buf.push_kv_str("userVerification", self.user_verification.as_str(), true);
        if let Some(att) = self.authenticator_attachment {
            buf.push_kv_str("authenticatorAttachment", att.as_str(), true);
        }
        buf.push_char('}');

        buf.push_key("excludeCredentials", true);
        buf.push_char('[');
        for (i, cred_id) in self.exclude_credentials.iter().enumerate() {
            if i > 0 {
                buf.push_char(',');
            }
            buf.push_char('{');
            buf.push_kv_str("type", "public-key", false);
            buf.push_kv_str("id", &base64url_encode(cred_id), true);
            buf.push_char('}');
        }
        buf.push_char(']');
        buf.push_char('}');
        buf.into_string()
    }
}

/// Options for `navigator.credentials.get({ publicKey, mediation })`.
#[derive(Debug, Clone)]
pub struct PublicKeyRequestOptions {
    pub rp_id: String,
    pub challenge: Vec<u8>,
    pub timeout_ms: u64,
    pub allow_credentials: Vec<Vec<u8>>,
    pub user_verification: UserVerificationRequirement,
    pub mediation: MediationRequirement,
}

impl PublicKeyRequestOptions {
    /// Serializes this assertion request into the JSON format expected by Android's
    /// `androidx.credentials.GetPublicKeyCredentialOption`.
    pub fn to_android_credential_manager_json(&self) -> String {
        let mut buf = JsonBuf::with_capacity(384);
        buf.push_char('{');
        buf.push_kv_str("rpId", &self.rp_id, false);
        buf.push_kv_str("challenge", &base64url_encode(&self.challenge), true);
        buf.push_kv_u64("timeout", self.timeout_ms, true);
        buf.push_kv_str("userVerification", self.user_verification.as_str(), true);
        buf.push_kv_str("mediation", self.mediation.as_str(), true);

        buf.push_key("allowCredentials", true);
        buf.push_char('[');
        for (i, cred_id) in self.allow_credentials.iter().enumerate() {
            if i > 0 {
                buf.push_char(',');
            }
            buf.push_char('{');
            buf.push_kv_str("type", "public-key", false);
            buf.push_kv_str("id", &base64url_encode(cred_id), true);
            buf.push_char('}');
        }
        buf.push_char(']');
        buf.push_char('}');
        buf.into_string()
    }
}

/// Stored WebAuthn Passkey credential metadata after successful registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyCredential {
    pub credential_id: Vec<u8>,
    pub rp_id: String,
    pub user_id: Vec<u8>,
    pub user_name: String,
    pub user_display_name: String,
    pub aaguid: [u8; 16],
    pub public_key_cbor: Vec<u8>,
    pub algorithm: CoseAlgorithm,
    pub sign_count: u32,
    pub backup_eligible: bool,
    pub backup_state: bool,
    pub transports: Vec<AuthenticatorTransport>,
    pub created_at_ms: u64,
    pub last_used_ms: u64,
}

/// Verified WebAuthn assertion response returned from `complete_get`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyAssertion {
    pub credential_id: Vec<u8>,
    pub rp_id: String,
    pub user_handle: Option<Vec<u8>>,
    pub client_data: ParsedClientData,
    pub authenticator_data: ParsedAuthenticatorData,
    pub signature: Vec<u8>,
}

/// Raw attestation response submitted by Android Credential Manager after `create()`.
#[derive(Debug, Clone)]
pub struct CreateCeremonyResponse {
    pub client_data_json: Vec<u8>,
    pub authenticator_data: Vec<u8>,
    pub transports: Vec<AuthenticatorTransport>,
}

/// Raw assertion response submitted by Android Credential Manager after `get()`.
#[derive(Debug, Clone)]
pub struct GetCeremonyResponse {
    pub credential_id: Vec<u8>,
    pub client_data_json: Vec<u8>,
    pub authenticator_data: Vec<u8>,
    pub signature: Vec<u8>,
    pub user_handle: Option<Vec<u8>>,
}

/// Kind of active WebAuthn ceremony tracked by [`CredentialManagerBridge`].
#[derive(Debug, Clone)]
pub enum WebAuthnCeremonyKind {
    Create(PublicKeyCreationOptions),
    Get(PublicKeyRequestOptions),
}

/// Active in-flight WebAuthn ceremony with origin binding and timeout enforcement.
#[derive(Debug, Clone)]
pub struct WebAuthnCeremony {
    pub ceremony_id: u64,
    pub caller_origin: String,
    pub verified_rp_id: String,
    pub started_at_ms: u64,
    pub deadline_ms: u64,
    pub kind: WebAuthnCeremonyKind,
}

/// Bridge between W3C WebAuthn (`navigator.credentials.create/get`) and Android's
/// `androidx.credentials.CredentialManager`, including RP-ID validation,
/// `clientDataJSON` / `authenticatorData` verification, passkey storage, and
/// deterministic virtual platform authenticator helpers.
#[derive(Debug)]
pub struct CredentialManagerBridge {
    ceremonies: HashMap<u64, WebAuthnCeremony>,
    passkeys: Vec<PasskeyCredential>,
    next_ceremony_id: u64,
    /// Deterministic local secret used only by the built-in virtual platform authenticator.
    virtual_key_seed: [u8; 32],
    total_registrations: u64,
    total_assertions: u64,
}

impl Default for CredentialManagerBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialManagerBridge {
    /// Creates a new [`CredentialManagerBridge`].
    pub fn new() -> Self {
        Self {
            ceremonies: HashMap::new(),
            passkeys: Vec::new(),
            next_ceremony_id: 1,
            virtual_key_seed: sha256(b"nirvana-android-virtual-passkey-seed-v1"),
            total_registrations: 0,
            total_assertions: 0,
        }
    }

    /// Initiates a WebAuthn Passkey registration (`create`) ceremony after validating
    /// origin, RP ID, challenge length, algorithm support, and `excludeCredentials`.
    pub fn begin_create(
        &mut self,
        caller_origin: &str,
        mut options: PublicKeyCreationOptions,
        now_ms: u64,
    ) -> Result<(u64, String), WebAuthnError> {
        let verified_rp_id = verify_rp_id_for_origin(caller_origin, &options.rp_id)?;
        options.rp_id = verified_rp_id.clone();

        if options.challenge.len() < 16 {
            return Err(WebAuthnError::NotAllowedError(
                "WebAuthn challenge must be at least 16 bytes".to_string(),
            ));
        }
        if options.user_id.is_empty() || options.user_id.len() > 64 {
            return Err(WebAuthnError::NotAllowedError(
                "WebAuthn user.id must be 1..=64 bytes".to_string(),
            ));
        }
        if options.pub_key_cred_params.is_empty() {
            return Err(WebAuthnError::NotSupportedError(
                "no supported COSE algorithm requested".to_string(),
            ));
        }
        // Check excludeCredentials against existing passkeys for this RP.
        for excluded in &options.exclude_credentials {
            if self
                .passkeys
                .iter()
                .any(|p| p.rp_id == verified_rp_id && p.credential_id == *excluded)
            {
                return Err(WebAuthnError::InvalidStateError(
                    "an excluded credential is already registered on this authenticator".to_string(),
                ));
            }
        }

        let timeout = options.timeout_ms.clamp(15_000, 600_000);
        options.timeout_ms = timeout;
        let android_json = options.to_android_credential_manager_json();
        let ceremony_id = self.next_ceremony_id;
        self.next_ceremony_id += 1;

        self.ceremonies.insert(
            ceremony_id,
            WebAuthnCeremony {
                ceremony_id,
                caller_origin: normalize_origin(caller_origin),
                verified_rp_id,
                started_at_ms: now_ms,
                deadline_ms: now_ms.saturating_add(timeout),
                kind: WebAuthnCeremonyKind::Create(options),
            },
        );
        Ok((ceremony_id, android_json))
    }

    /// Completes a registration ceremony by verifying `clientDataJSON`,
    /// `authenticatorData` (`rpIdHash`, UP/UV/BE/BS flags, COSE public key),
    /// and persisting the resulting [`PasskeyCredential`].
    pub fn complete_create(
        &mut self,
        ceremony_id: u64,
        response: CreateCeremonyResponse,
        now_ms: u64,
    ) -> Result<PasskeyCredential, WebAuthnError> {
        let ceremony = self
            .ceremonies
            .remove(&ceremony_id)
            .ok_or(WebAuthnError::CeremonyNotFound)?;
        if now_ms > ceremony.deadline_ms {
            return Err(WebAuthnError::CeremonyExpired);
        }
        let options = match ceremony.kind {
            WebAuthnCeremonyKind::Create(o) => o,
            WebAuthnCeremonyKind::Get(_) => return Err(WebAuthnError::TypeMismatch),
        };

        let _client_data = parse_and_verify_client_data(
            &response.client_data_json,
            "webauthn.create",
            &options.challenge,
            &ceremony.caller_origin,
            false,
        )?;

        let require_uv = options.user_verification == UserVerificationRequirement::Required;
        let auth_data = parse_and_verify_authenticator_data(
            &response.authenticator_data,
            &ceremony.verified_rp_id,
            require_uv,
            true,
        )?;
        let attested = auth_data
            .attested_credential
            .ok_or_else(|| WebAuthnError::MalformedAuthenticatorData("missing attested credential".to_string()))?;

        if !options.pub_key_cred_params.contains(&attested.public_key.alg) {
            return Err(WebAuthnError::NotSupportedError(
                "authenticator returned unrequested COSE algorithm".to_string(),
            ));
        }

        let cred = PasskeyCredential {
            credential_id: attested.credential_id,
            rp_id: ceremony.verified_rp_id,
            user_id: options.user_id,
            user_name: options.user_name,
            user_display_name: options.user_display_name,
            aaguid: attested.aaguid,
            public_key_cbor: attested.public_key.raw_cbor,
            algorithm: attested.public_key.alg,
            sign_count: auth_data.sign_count,
            backup_eligible: auth_data.flags.backup_eligible(),
            backup_state: auth_data.flags.backup_state(),
            transports: response.transports,
            created_at_ms: now_ms,
            last_used_ms: now_ms,
        };

        // Replace any existing discoverable credential with the same (rp_id, user_id) per spec.
        self.passkeys
            .retain(|p| !(p.rp_id == cred.rp_id && p.user_id == cred.user_id));
        self.passkeys.push(cred.clone());
        self.total_registrations += 1;
        Ok(cred)
    }

    /// Initiates a WebAuthn Passkey authentication (`get`) ceremony.
    pub fn begin_get(
        &mut self,
        caller_origin: &str,
        mut options: PublicKeyRequestOptions,
        now_ms: u64,
    ) -> Result<(u64, String), WebAuthnError> {
        let verified_rp_id = verify_rp_id_for_origin(caller_origin, &options.rp_id)?;
        options.rp_id = verified_rp_id.clone();

        if options.challenge.len() < 16 {
            return Err(WebAuthnError::NotAllowedError(
                "WebAuthn challenge must be at least 16 bytes".to_string(),
            ));
        }

        let timeout = options.timeout_ms.clamp(15_000, 600_000);
        options.timeout_ms = timeout;
        let android_json = options.to_android_credential_manager_json();
        let ceremony_id = self.next_ceremony_id;
        self.next_ceremony_id += 1;

        self.ceremonies.insert(
            ceremony_id,
            WebAuthnCeremony {
                ceremony_id,
                caller_origin: normalize_origin(caller_origin),
                verified_rp_id,
                started_at_ms: now_ms,
                deadline_ms: now_ms.saturating_add(timeout),
                kind: WebAuthnCeremonyKind::Get(options),
            },
        );
        Ok((ceremony_id, android_json))
    }

    /// Completes an authentication (`get`) ceremony, verifying `clientDataJSON`,
    /// `authenticatorData`, `allowCredentials`, and monotonic `sign_count`.
    pub fn complete_get(
        &mut self,
        ceremony_id: u64,
        response: GetCeremonyResponse,
        now_ms: u64,
    ) -> Result<PasskeyAssertion, WebAuthnError> {
        let ceremony = self
            .ceremonies
            .remove(&ceremony_id)
            .ok_or(WebAuthnError::CeremonyNotFound)?;
        if now_ms > ceremony.deadline_ms {
            return Err(WebAuthnError::CeremonyExpired);
        }
        let options = match ceremony.kind {
            WebAuthnCeremonyKind::Get(o) => o,
            WebAuthnCeremonyKind::Create(_) => return Err(WebAuthnError::TypeMismatch),
        };

        if !options.allow_credentials.is_empty()
            && !options
                .allow_credentials
                .iter()
                .any(|id| *id == response.credential_id)
        {
            return Err(WebAuthnError::CredentialNotFound);
        }

        let client_data = parse_and_verify_client_data(
            &response.client_data_json,
            "webauthn.get",
            &options.challenge,
            &ceremony.caller_origin,
            false,
        )?;

        let require_uv = options.user_verification == UserVerificationRequirement::Required;
        let auth_data = parse_and_verify_authenticator_data(
            &response.authenticator_data,
            &ceremony.verified_rp_id,
            require_uv,
            false,
        )?;

        if response.signature.is_empty() {
            return Err(WebAuthnError::NotAllowedError(
                "empty WebAuthn assertion signature".to_string(),
            ));
        }

        // Update stored passkey metadata & enforce monotonic sign_count (clone detection).
        if let Some(stored) = self
            .passkeys
            .iter_mut()
            .find(|p| p.rp_id == ceremony.verified_rp_id && p.credential_id == response.credential_id)
        {
            if stored.sign_count > 0 && auth_data.sign_count > 0 && auth_data.sign_count <= stored.sign_count {
                return Err(WebAuthnError::SignCountRegression {
                    stored: stored.sign_count,
                    received: auth_data.sign_count,
                });
            }
            stored.sign_count = auth_data.sign_count;
            stored.last_used_ms = now_ms;
        }

        self.total_assertions += 1;
        Ok(PasskeyAssertion {
            credential_id: response.credential_id,
            rp_id: ceremony.verified_rp_id,
            user_handle: response.user_handle,
            client_data,
            authenticator_data: auth_data,
            signature: response.signature,
        })
    }

    /// Aborts a pending WebAuthn ceremony (e.g. `AbortController.abort()` or navigation).
    pub fn abort_ceremony(&mut self, ceremony_id: u64) -> bool {
        self.ceremonies.remove(&ceremony_id).is_some()
    }

    /// Aborts all pending ceremonies belonging to a specific origin (e.g. on navigation).
    pub fn abort_ceremonies_for_origin(&mut self, origin: &str) -> usize {
        let norm = normalize_origin(origin);
        let before = self.ceremonies.len();
        self.ceremonies.retain(|_, c| c.caller_origin != norm);
        before - self.ceremonies.len()
    }

    /// Prunes expired ceremonies whose deadline has passed.
    pub fn prune_expired(&mut self, now_ms: u64) -> usize {
        let before = self.ceremonies.len();
        self.ceremonies.retain(|_, c| now_ms <= c.deadline_ms);
        before - self.ceremonies.len()
    }

    /// Lists stored passkeys discoverable for `rp_id` (used for Conditional UI / Autofill Passkeys).
    pub fn passkeys_for_rp(&self, rp_id: &str) -> Vec<&PasskeyCredential> {
        let norm = rp_id.trim().trim_end_matches('.').to_ascii_lowercase();
        self.passkeys.iter().filter(|p| p.rp_id == norm).collect()
    }

    /// Returns the number of active in-flight ceremonies.
    pub fn active_ceremony_count(&self) -> usize {
        self.ceremonies.len()
    }

    /// Returns total completed registrations and assertions.
    pub fn stats(&self) -> (u64, u64) {
        (self.total_registrations, self.total_assertions)
    }

    /// Builds a spec-compliant virtual platform authenticator registration response
    /// for an active `create` ceremony (useful for Android emulator & integration tests).
    pub fn simulate_platform_create(
        &self,
        ceremony_id: u64,
        user_verified: bool,
        backup_eligible: bool,
    ) -> Result<CreateCeremonyResponse, WebAuthnError> {
        let ceremony = self
            .ceremonies
            .get(&ceremony_id)
            .ok_or(WebAuthnError::CeremonyNotFound)?;
        let options = match &ceremony.kind {
            WebAuthnCeremonyKind::Create(o) => o,
            WebAuthnCeremonyKind::Get(_) => return Err(WebAuthnError::TypeMismatch),
        };

        let mut cd = JsonBuf::with_capacity(192);
        cd.push_char('{');
        cd.push_kv_str("type", "webauthn.create", false);
        cd.push_kv_str("challenge", &base64url_encode(&options.challenge), true);
        cd.push_kv_str("origin", &ceremony.caller_origin, true);
        cd.push_kv_bool("crossOrigin", false, true);
        cd.push_char('}');
        let client_data_json = cd.into_string().into_bytes();

        // Derive deterministic credential ID & EC2 P-256 coordinates.
        let mut id_input = Vec::new();
        id_input.extend_from_slice(ceremony.verified_rp_id.as_bytes());
        id_input.push(b':');
        id_input.extend_from_slice(&options.user_id);
        let cred_id = hmac_sha256(&self.virtual_key_seed, &id_input).to_vec();
        let x = hmac_sha256(&self.virtual_key_seed, &[&cred_id[..], b":x"].concat());
        let y = hmac_sha256(&self.virtual_key_seed, &[&cred_id[..], b":y"].concat());
        let cose_key = encode_es256_cose_key(&x, &y);

        let mut flags = AuthenticatorDataFlags::UP | AuthenticatorDataFlags::AT;
        if user_verified {
            flags |= AuthenticatorDataFlags::UV;
        }
        if backup_eligible {
            flags |= AuthenticatorDataFlags::BE | AuthenticatorDataFlags::BS;
        }

        let rp_id_hash = sha256(ceremony.verified_rp_id.as_bytes());
        let aaguid: [u8; 16] = [
            0x4e, 0x69, 0x72, 0x76, 0x61, 0x6e, 0x61, 0x2d,
            0x50, 0x61, 0x73, 0x73, 0x6b, 0x65, 0x79, 0x01,
        ];
        let mut auth_data = Vec::with_capacity(37 + 16 + 2 + cred_id.len() + cose_key.len());
        auth_data.extend_from_slice(&rp_id_hash);
        auth_data.push(flags);
        auth_data.extend_from_slice(&1u32.to_be_bytes());
        auth_data.extend_from_slice(&aaguid);
        auth_data.extend_from_slice(&(cred_id.len() as u16).to_be_bytes());
        auth_data.extend_from_slice(&cred_id);
        auth_data.extend_from_slice(&cose_key);

        Ok(CreateCeremonyResponse {
            client_data_json,
            authenticator_data: auth_data,
            transports: vec![AuthenticatorTransport::Internal, AuthenticatorTransport::Hybrid],
        })
    }

    /// Builds a spec-compliant virtual platform authenticator assertion response
    /// for an active `get` ceremony.
    pub fn simulate_platform_get(
        &self,
        ceremony_id: u64,
        credential_id: &[u8],
        user_verified: bool,
        sign_count: u32,
    ) -> Result<GetCeremonyResponse, WebAuthnError> {
        let ceremony = self
            .ceremonies
            .get(&ceremony_id)
            .ok_or(WebAuthnError::CeremonyNotFound)?;
        let options = match &ceremony.kind {
            WebAuthnCeremonyKind::Get(o) => o,
            WebAuthnCeremonyKind::Create(_) => return Err(WebAuthnError::TypeMismatch),
        };

        let stored = self
            .passkeys
            .iter()
            .find(|p| p.rp_id == ceremony.verified_rp_id && p.credential_id == credential_id)
            .ok_or(WebAuthnError::CredentialNotFound)?;

        let mut cd = JsonBuf::with_capacity(192);
        cd.push_char('{');
        cd.push_kv_str("type", "webauthn.get", false);
        cd.push_kv_str("challenge", &base64url_encode(&options.challenge), true);
        cd.push_kv_str("origin", &ceremony.caller_origin, true);
        cd.push_kv_bool("crossOrigin", false, true);
        cd.push_char('}');
        let client_data_json = cd.into_string().into_bytes();

        let mut flags = AuthenticatorDataFlags::UP;
        if user_verified {
            flags |= AuthenticatorDataFlags::UV;
        }
        if stored.backup_eligible {
            flags |= AuthenticatorDataFlags::BE;
        }
        if stored.backup_state {
            flags |= AuthenticatorDataFlags::BS;
        }

        let rp_id_hash = sha256(ceremony.verified_rp_id.as_bytes());
        let mut auth_data = Vec::with_capacity(37);
        auth_data.extend_from_slice(&rp_id_hash);
        auth_data.push(flags);
        auth_data.extend_from_slice(&sign_count.to_be_bytes());

        let client_data_hash = sha256(&client_data_json);
        let mut signed_payload = Vec::with_capacity(auth_data.len() + 32);
        signed_payload.extend_from_slice(&auth_data);
        signed_payload.extend_from_slice(&client_data_hash);
        let signature = hmac_sha256(&self.virtual_key_seed, &signed_payload).to_vec();

        Ok(GetCeremonyResponse {
            credential_id: credential_id.to_vec(),
            client_data_json,
            authenticator_data: auth_data,
            signature,
            user_handle: Some(stored.user_id.clone()),
        })
    }
}

// ============================================================================
// Section 3: Chrome Autoplay Policy & Media Engagement Index (F-13, I-14..I-15)
// ============================================================================

/// Configuration parameters for Chrome's Media Engagement Index (MEI) scoring
/// with upper/lower hysteresis thresholds (matching `media_engagement_score.cc`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaEngagementConfig {
    /// Minimum number of top-level origin visits before MEI can become high.
    pub min_visits: u32,
    /// Score ratio (`media_playbacks / visits`) required to transition to high engagement.
    pub high_score_threshold: f64,
    /// Lower hysteresis threshold below which a high-engagement origin drops back to low.
    pub low_score_threshold: f64,
    /// Minimum continuous audible playback duration in milliseconds (Chrome default: 7,000 ms).
    pub min_audible_duration_ms: u64,
    /// Minimum visible video frame width in CSS pixels (Chrome default: 200 px).
    pub min_video_width_px: u32,
    /// Minimum visible video frame height in CSS pixels (Chrome default: 140 px).
    pub min_video_height_px: u32,
    /// Maximum age of an inactive record before pruning (default: 30 days in ms).
    pub record_expiry_ms: u64,
}

impl MediaEngagementConfig {
    /// Chrome Android mobile default MEI thresholds (5 visits, 0.30/0.20 hysteresis).
    pub fn android_default() -> Self {
        Self {
            min_visits: 5,
            high_score_threshold: 0.30,
            low_score_threshold: 0.20,
            min_audible_duration_ms: 7_000,
            min_video_width_px: 200,
            min_video_height_px: 140,
            record_expiry_ms: 30 * 24 * 3600 * 1000,
        }
    }

    /// Chrome Desktop default MEI thresholds (20 visits, 0.30/0.20 hysteresis).
    pub fn desktop_default() -> Self {
        Self {
            min_visits: 20,
            ..Self::android_default()
        }
    }
}

impl Default for MediaEngagementConfig {
    fn default() -> Self {
        Self::android_default()
    }
}

/// Observation of a media playback session used to evaluate MEI significance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlaybackObservation {
    pub duration_ms: u64,
    pub muted: bool,
    pub volume: f32,
    pub video_width_px: u32,
    pub video_height_px: u32,
    pub audio_only: bool,
    pub in_background: bool,
    pub timestamp_ms: u64,
}

/// Per-origin Media Engagement Index record.
#[derive(Debug, Clone, PartialEq)]
pub struct OriginEngagementRecord {
    pub origin: String,
    pub visits: u32,
    pub media_playbacks: u32,
    pub last_visit_ms: u64,
    pub last_media_playback_ms: u64,
    pub has_high_score: bool,
}

impl OriginEngagementRecord {
    /// Computes the current MEI score in `[0.0, 1.0]`.
    pub fn score(&self, min_visits: u32) -> f64 {
        if self.visits < min_visits || self.visits == 0 {
            return 0.0;
        }
        (self.media_playbacks as f64 / self.visits as f64).clamp(0.0, 1.0)
    }

    /// Recomputes `has_high_score` using Chrome's upper/lower hysteresis thresholds.
    pub fn recompute_high_score(&mut self, cfg: &MediaEngagementConfig) {
        let s = self.score(cfg.min_visits);
        if self.has_high_score {
            if s < cfg.low_score_threshold {
                self.has_high_score = false;
            }
        } else if s >= cfg.high_score_threshold {
            self.has_high_score = true;
        }
    }
}

/// Chrome-aligned Media Engagement Index (MEI) service tracking per-origin visits,
/// significant audible media playbacks, preloaded allowlist origins, and hysteresis scoring.
#[derive(Debug, Clone)]
pub struct MediaEngagementIndex {
    pub config: MediaEngagementConfig,
    records: HashMap<String, OriginEngagementRecord>,
    /// Origins preloaded as high-engagement (mirrors Chrome's `MEIPreload` component).
    preloaded_origins: HashSet<String>,
    /// Tracks whether the current visit to an origin already recorded a significant playback
    /// (Chrome caps significant playbacks at 1 per visit).
    playback_recorded_this_visit: HashSet<String>,
}

impl Default for MediaEngagementIndex {
    fn default() -> Self {
        Self::new(MediaEngagementConfig::android_default())
    }
}

impl MediaEngagementIndex {
    /// Creates a new [`MediaEngagementIndex`] with the given configuration.
    pub fn new(config: MediaEngagementConfig) -> Self {
        Self {
            config,
            records: HashMap::new(),
            preloaded_origins: HashSet::new(),
            playback_recorded_this_visit: HashSet::new(),
        }
    }

    /// Adds an origin to the preloaded MEI allowlist.
    pub fn add_preloaded_origin(&mut self, origin: &str) {
        self.preloaded_origins.insert(normalize_origin(origin));
    }

    /// Removes an origin from the preloaded MEI allowlist.
    pub fn remove_preloaded_origin(&mut self, origin: &str) -> bool {
        self.preloaded_origins.remove(&normalize_origin(origin))
    }

    /// Records a top-level navigation visit to `origin` and resets the per-visit playback flag.
    pub fn record_visit(&mut self, origin: &str, now_ms: u64) {
        let norm = normalize_origin(origin);
        self.playback_recorded_this_visit.remove(&norm);
        let entry = self
            .records
            .entry(norm.clone())
            .or_insert_with(|| OriginEngagementRecord {
                origin: norm,
                visits: 0,
                media_playbacks: 0,
                last_visit_ms: now_ms,
                last_media_playback_ms: 0,
                has_high_score: false,
            });
        entry.visits = entry.visits.saturating_add(1);
        entry.last_visit_ms = now_ms;
        entry.recompute_high_score(&self.config);
    }

    /// Evaluates whether `obs` qualifies as a Chrome-significant media playback.
    pub fn is_significant_playback(&self, obs: &PlaybackObservation) -> bool {
        if obs.in_background || obs.muted || obs.volume <= 0.0 {
            return false;
        }
        if obs.duration_ms < self.config.min_audible_duration_ms {
            return false;
        }
        if !obs.audio_only
            && (obs.video_width_px < self.config.min_video_width_px
                || obs.video_height_px < self.config.min_video_height_px)
        {
            return false;
        }
        true
    }

    /// Records a media playback observation for `origin`. Returns `true` if the
    /// playback was counted as significant for MEI (capped at 1 per visit).
    pub fn record_playback(&mut self, origin: &str, obs: PlaybackObservation) -> bool {
        if !self.is_significant_playback(&obs) {
            return false;
        }
        let norm = normalize_origin(origin);
        if self.playback_recorded_this_visit.contains(&norm) {
            return false;
        }
        let entry = self
            .records
            .entry(norm.clone())
            .or_insert_with(|| OriginEngagementRecord {
                origin: norm.clone(),
                visits: 1,
                media_playbacks: 0,
                last_visit_ms: obs.timestamp_ms,
                last_media_playback_ms: 0,
                has_high_score: false,
            });
        if entry.media_playbacks < entry.visits {
            entry.media_playbacks += 1;
        }
        entry.last_media_playback_ms = obs.timestamp_ms;
        entry.recompute_high_score(&self.config);
        self.playback_recorded_this_visit.insert(norm);
        true
    }

    /// Returns true if `origin` currently qualifies as high media engagement
    /// (either via earned MEI score or preloaded MEI allowlist).
    pub fn is_high_engagement(&self, origin: &str) -> bool {
        let norm = normalize_origin(origin);
        if self.preloaded_origins.contains(&norm) {
            return true;
        }
        self.records
            .get(&norm)
            .map_or(false, |r| r.has_high_score)
    }

    /// Returns the numeric MEI score in `[0.0, 1.0]` for `origin`.
    pub fn score_for_origin(&self, origin: &str) -> f64 {
        let norm = normalize_origin(origin);
        if self.preloaded_origins.contains(&norm) {
            return 1.0;
        }
        self.records
            .get(&norm)
            .map_or(0.0, |r| r.score(self.config.min_visits))
    }

    /// Returns the raw [`OriginEngagementRecord`] for `origin`, if tracked.
    pub fn record_for_origin(&self, origin: &str) -> Option<&OriginEngagementRecord> {
        self.records.get(&normalize_origin(origin))
    }

    /// Removes stale origin records older than `config.record_expiry_ms`.
    pub fn prune_stale_records(&mut self, now_ms: u64) -> usize {
        let expiry = self.config.record_expiry_ms;
        let before = self.records.len();
        self.records
            .retain(|_, r| now_ms.saturating_sub(r.last_visit_ms) <= expiry);
        before - self.records.len()
    }

    /// Returns the total number of tracked origins.
    pub fn tracked_origin_count(&self) -> usize {
        self.records.len()
    }
}

/// Global autoplay policy mode (mirrors Chromium's `AutoplayPolicy::Type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoplayPolicyMode {
    /// Chrome default: muted always allowed; unmuted requires user activation, high MEI, or PWA.
    DocumentUserActivationRequired,
    /// Strict mode: every unmuted playback requires an explicit user gesture (ignores MEI).
    UserGestureRequired,
    /// Permissive mode: autoplay always allowed (e.g. enterprise kiosk or WebView override).
    NoUserGestureRequired,
}

/// Per-origin user content setting override for autoplay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoplaySiteSetting {
    Default,
    Allow,
    AllowMutedOnly,
    Block,
}

/// Context describing an attempted media `play()` / `autoplay` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoplayRequest {
    pub origin: String,
    pub muted: bool,
    pub has_audio_track: bool,
    pub audio_only: bool,
    pub in_background: bool,
    pub is_cross_origin_iframe: bool,
    pub iframe_autoplay_delegated: bool,
    pub is_pwa_installed: bool,
    pub is_capturing_media: bool,
    pub now_ms: u64,
}

impl AutoplayRequest {
    /// Convenience constructor for a foreground top-level media element request.
    pub fn foreground(origin: impl Into<String>, muted: bool, audio_only: bool, now_ms: u64) -> Self {
        Self {
            origin: origin.into(),
            muted,
            has_audio_track: true,
            audio_only,
            in_background: false,
            is_cross_origin_iframe: false,
            iframe_autoplay_delegated: false,
            is_pwa_installed: false,
            is_capturing_media: false,
            now_ms,
        }
    }
}

/// Specific reason explaining why an autoplay request was allowed or blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoplayDecisionReason {
    AllowedPolicyNoGestureRequired,
    AllowedSiteSetting,
    AllowedMutedOrSilent,
    AllowedUserActivation,
    AllowedHighMediaEngagement,
    AllowedInstalledPwa,
    AllowedActiveMediaCapture,
    BlockedSiteSetting,
    BlockedBackgroundTab,
    BlockedCrossOriginIframeNoDelegation,
    BlockedRequiresUserActivation,
}

/// Result of evaluating an [`AutoplayRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoplayDecision {
    pub allowed: bool,
    pub reason: AutoplayDecisionReason,
    /// True if the caller may fall back to muted autoplay.
    pub can_fallback_muted: bool,
}

/// Cumulative telemetry counters for autoplay evaluations.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AutoplayTelemetry {
    pub total_checks: u64,
    pub allowed_count: u64,
    pub blocked_count: u64,
    pub allowed_by_muted: u64,
    pub allowed_by_activation: u64,
    pub allowed_by_mei: u64,
    pub blocked_background: u64,
}

/// Chrome-aligned Autoplay Policy engine combining [`MediaEngagementIndex`],
/// per-site overrides, background-tab gating, iframe `allow="autoplay"` delegation,
/// and HTML sticky user activation.
#[derive(Debug, Clone)]
pub struct AutoplayPolicyEngine {
    pub mode: AutoplayPolicyMode,
    pub mei: MediaEngagementIndex,
    site_settings: HashMap<String, AutoplaySiteSetting>,
    telemetry: AutoplayTelemetry,
}

impl Default for AutoplayPolicyEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoplayPolicyEngine {
    /// Creates a new [`AutoplayPolicyEngine`] using Chrome's default
    /// `DocumentUserActivationRequired` policy and Android MEI thresholds.
    pub fn new() -> Self {
        Self {
            mode: AutoplayPolicyMode::DocumentUserActivationRequired,
            mei: MediaEngagementIndex::default(),
            site_settings: HashMap::new(),
            telemetry: AutoplayTelemetry::default(),
        }
    }

    /// Sets a per-origin autoplay content setting override.
    pub fn set_site_setting(&mut self, origin: &str, setting: AutoplaySiteSetting) {
        let norm = normalize_origin(origin);
        if setting == AutoplaySiteSetting::Default {
            self.site_settings.remove(&norm);
        } else {
            self.site_settings.insert(norm, setting);
        }
    }

    /// Returns the effective per-origin autoplay setting.
    pub fn site_setting(&self, origin: &str) -> AutoplaySiteSetting {
        self.site_settings
            .get(&normalize_origin(origin))
            .copied()
            .unwrap_or(AutoplaySiteSetting::Default)
    }

    /// Evaluates whether media playback described by `req` is allowed to autoplay
    /// given the document's sticky user activation state (`has_sticky_activation`).
    pub fn evaluate(
        &mut self,
        req: &AutoplayRequest,
        has_sticky_activation: bool,
    ) -> AutoplayDecision {
        self.telemetry.total_checks += 1;
        let setting = self.site_setting(&req.origin);
        let is_silent = req.muted || !req.has_audio_track;

        // 1. Explicit site block overrides everything.
        if setting == AutoplaySiteSetting::Block {
            self.telemetry.blocked_count += 1;
            return AutoplayDecision {
                allowed: false,
                reason: AutoplayDecisionReason::BlockedSiteSetting,
                can_fallback_muted: false,
            };
        }

        // 2. Background tabs block unmuted autoplay unless site explicitly allows or capturing media.
        if req.in_background && !is_silent && setting != AutoplaySiteSetting::Allow && !req.is_capturing_media {
            self.telemetry.blocked_count += 1;
            self.telemetry.blocked_background += 1;
            return AutoplayDecision {
                allowed: false,
                reason: AutoplayDecisionReason::BlockedBackgroundTab,
                can_fallback_muted: !req.audio_only,
            };
        }

        // 3. Muted / audio-less video is always allowed unless site blocked (or audio-only muted in background).
        if is_silent && !req.audio_only {
            self.telemetry.allowed_count += 1;
            self.telemetry.allowed_by_muted += 1;
            return AutoplayDecision {
                allowed: true,
                reason: AutoplayDecisionReason::AllowedMutedOrSilent,
                can_fallback_muted: true,
            };
        }

        // 4. Site setting AllowMutedOnly blocks unmuted playback.
        if setting == AutoplaySiteSetting::AllowMutedOnly && !is_silent {
            self.telemetry.blocked_count += 1;
            return AutoplayDecision {
                allowed: false,
                reason: AutoplayDecisionReason::BlockedSiteSetting,
                can_fallback_muted: !req.audio_only,
            };
        }

        // 5. Permissive policy mode or explicit per-site Allow.
        if self.mode == AutoplayPolicyMode::NoUserGestureRequired {
            self.telemetry.allowed_count += 1;
            return AutoplayDecision {
                allowed: true,
                reason: AutoplayDecisionReason::AllowedPolicyNoGestureRequired,
                can_fallback_muted: true,
            };
        }
        if setting == AutoplaySiteSetting::Allow {
            self.telemetry.allowed_count += 1;
            return AutoplayDecision {
                allowed: true,
                reason: AutoplayDecisionReason::AllowedSiteSetting,
                can_fallback_muted: true,
            };
        }

        // 6. Cross-origin iframes require Permissions Policy `allow="autoplay"` delegation
        //    to inherit parent user activation or MEI.
        if req.is_cross_origin_iframe && !req.iframe_autoplay_delegated && !has_sticky_activation {
            self.telemetry.blocked_count += 1;
            return AutoplayDecision {
                allowed: false,
                reason: AutoplayDecisionReason::BlockedCrossOriginIframeNoDelegation,
                can_fallback_muted: !req.audio_only,
            };
        }

        // 7. Installed PWA / WebAPK or active getUserMedia capture bypasses gesture gate.
        if req.is_pwa_installed {
            self.telemetry.allowed_count += 1;
            return AutoplayDecision {
                allowed: true,
                reason: AutoplayDecisionReason::AllowedInstalledPwa,
                can_fallback_muted: true,
            };
        }
        if req.is_capturing_media {
            self.telemetry.allowed_count += 1;
            return AutoplayDecision {
                allowed: true,
                reason: AutoplayDecisionReason::AllowedActiveMediaCapture,
                can_fallback_muted: true,
            };
        }

        // 8. Document sticky user activation.
        if has_sticky_activation {
            if !req.is_cross_origin_iframe || req.iframe_autoplay_delegated {
                self.telemetry.allowed_count += 1;
                self.telemetry.allowed_by_activation += 1;
                return AutoplayDecision {
                    allowed: true,
                    reason: AutoplayDecisionReason::AllowedUserActivation,
                    can_fallback_muted: true,
                };
            }
        }

        // 9. High Media Engagement Index (only in Chrome default DocumentUserActivationRequired mode).
        if self.mode == AutoplayPolicyMode::DocumentUserActivationRequired
            && (!req.is_cross_origin_iframe || req.iframe_autoplay_delegated)
            && self.mei.is_high_engagement(&req.origin)
        {
            self.telemetry.allowed_count += 1;
            self.telemetry.allowed_by_mei += 1;
            return AutoplayDecision {
                allowed: true,
                reason: AutoplayDecisionReason::AllowedHighMediaEngagement,
                can_fallback_muted: true,
            };
        }

        // 10. Muted audio-only fallback check: muted audio is silent so allow if explicitly muted.
        if is_silent {
            self.telemetry.allowed_count += 1;
            self.telemetry.allowed_by_muted += 1;
            return AutoplayDecision {
                allowed: true,
                reason: AutoplayDecisionReason::AllowedMutedOrSilent,
                can_fallback_muted: true,
            };
        }

        self.telemetry.blocked_count += 1;
        AutoplayDecision {
            allowed: false,
            reason: AutoplayDecisionReason::BlockedRequiresUserActivation,
            can_fallback_muted: !req.audio_only,
        }
    }

    /// Returns cumulative autoplay decision telemetry.
    pub fn telemetry(&self) -> AutoplayTelemetry {
        self.telemetry
    }
}

// ============================================================================
// Section 4: HTML User Activation State Machine (I-16)
// ============================================================================

/// Default HTML Living Standard §6.4.4 transient activation expiry (5,000 ms).
pub const DEFAULT_TRANSIENT_ACTIVATION_MS: u64 = 5_000;

/// User input event types evaluated for HTML User Activation eligibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivationTrigger {
    Click,
    TouchEnd,
    PointerUp,
    MouseUp,
    KeyDown,
    KeyDownEscape,
    KeyDownModifierOnly,
    Submit,
    GamepadButton,
    Scroll,
    Hover,
}

impl ActivationTrigger {
    /// Returns true if this event is a valid HTML "activation triggering input event"
    /// per HTML Living Standard §6.4.4 (scroll, hover, Escape, and modifier-only keys
    /// do NOT trigger user activation).
    pub fn is_valid_activation_trigger(self) -> bool {
        matches!(
            self,
            Self::Click
                | Self::TouchEnd
                | Self::PointerUp
                | Self::MouseUp
                | Self::KeyDown
                | Self::Submit
                | Self::GamepadButton
        )
    }
}

/// Snapshot of a frame's `navigator.userActivation` (`hasBeenActive` & `isActive`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserActivationSnapshot {
    pub has_been_active: bool,
    pub is_active: bool,
    pub remaining_transient_ms: u64,
}

/// Per-frame activation timestamps.
#[derive(Debug, Default, Clone, Copy)]
struct FrameActivationState {
    sticky: bool,
    last_activation_ms: Option<u64>,
    parent_frame_id: Option<u64>,
}

/// HTML Living Standard §6.4.4 User Activation state machine tracking sticky activation,
/// 5-second transient activation, cross-frame ancestor propagation, and transient
/// consumption for gated APIs (`requestFullscreen`, `navigator.share`, `window.open`,
/// `requestPictureInPicture`).
#[derive(Debug, Clone)]
pub struct UserActivationTracker {
    pub transient_duration_ms: u64,
    frames: HashMap<u64, FrameActivationState>,
    total_activations: u64,
    total_consumptions: u64,
    recent_triggers: VecDeque<(u64, u64, ActivationTrigger)>,
}

impl Default for UserActivationTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl UserActivationTracker {
    /// Main top-level frame ID (`0`).
    pub const MAIN_FRAME_ID: u64 = 0;

    /// Creates a new [`UserActivationTracker`] with the standard 5,000 ms transient window.
    pub fn new() -> Self {
        let mut frames = HashMap::new();
        frames.insert(Self::MAIN_FRAME_ID, FrameActivationState::default());
        Self {
            transient_duration_ms: DEFAULT_TRANSIENT_ACTIVATION_MS,
            frames,
            total_activations: 0,
            total_consumptions: 0,
            recent_triggers: VecDeque::with_capacity(32),
        }
    }

    /// Registers a child frame under `parent_frame_id` for ancestor activation propagation.
    pub fn register_child_frame(&mut self, frame_id: u64, parent_frame_id: u64) {
        self.frames.insert(
            frame_id,
            FrameActivationState {
                sticky: false,
                last_activation_ms: None,
                parent_frame_id: Some(parent_frame_id),
            },
        );
    }

    /// Unregisters a removed child frame.
    pub fn remove_frame(&mut self, frame_id: u64) {
        if frame_id != Self::MAIN_FRAME_ID {
            self.frames.remove(&frame_id);
        }
    }

    /// Notifies the tracker of a user input event on `frame_id` at `now_ms`.
    /// Returns `true` if the event triggered user activation.
    ///
    /// Per HTML §6.4.4, activating a child iframe also activates all ancestor frames.
    pub fn notify_activation(
        &mut self,
        frame_id: u64,
        trigger: ActivationTrigger,
        now_ms: u64,
    ) -> bool {
        if !trigger.is_valid_activation_trigger() {
            return false;
        }

        // Collect frame and all ancestors (guarding against accidental cycles).
        let mut chain = Vec::with_capacity(4);
        let mut cur = Some(frame_id);
        while let Some(id) = cur {
            if chain.contains(&id) || chain.len() > 32 {
                break;
            }
            chain.push(id);
            cur = self.frames.get(&id).and_then(|f| f.parent_frame_id);
        }
        if !chain.contains(&Self::MAIN_FRAME_ID) {
            chain.push(Self::MAIN_FRAME_ID);
        }

        for id in chain {
            let entry = self.frames.entry(id).or_default();
            entry.sticky = true;
            entry.last_activation_ms = Some(now_ms);
        }

        self.total_activations += 1;
        if self.recent_triggers.len() == 32 {
            self.recent_triggers.pop_front();
        }
        self.recent_triggers.push_back((now_ms, frame_id, trigger));
        true
    }

    /// Returns `navigator.userActivation.hasBeenActive` (sticky activation) for `frame_id`.
    pub fn is_sticky_active(&self, frame_id: u64) -> bool {
        self.frames.get(&frame_id).map_or(false, |f| f.sticky)
    }

    /// Returns `navigator.userActivation.isActive` (transient activation) for `frame_id` at `now_ms`.
    pub fn is_transient_active(&self, frame_id: u64, now_ms: u64) -> bool {
        self.remaining_transient_ms(frame_id, now_ms) > 0
    }

    /// Returns remaining transient activation window in milliseconds (`0` if expired).
    pub fn remaining_transient_ms(&self, frame_id: u64, now_ms: u64) -> u64 {
        let Some(last) = self.frames.get(&frame_id).and_then(|f| f.last_activation_ms) else {
            return 0;
        };
        if now_ms < last {
            return 0;
        }
        let elapsed = now_ms - last;
        self.transient_duration_ms.saturating_sub(elapsed)
    }

    /// Returns the combined [`UserActivationSnapshot`] for `frame_id` at `now_ms`.
    pub fn snapshot(&self, frame_id: u64, now_ms: u64) -> UserActivationSnapshot {
        let rem = self.remaining_transient_ms(frame_id, now_ms);
        UserActivationSnapshot {
            has_been_active: self.is_sticky_active(frame_id),
            is_active: rem > 0,
            remaining_transient_ms: rem,
        }
    }

    /// Consumes transient user activation across the entire frame tree (per HTML §6.4.4
    /// "consume user activation"). Sticky activation remains `true`.
    /// Returns `true` if transient activation was active and has now been consumed.
    pub fn consume_transient_activation(&mut self, frame_id: u64, now_ms: u64) -> bool {
        if !self.is_transient_active(frame_id, now_ms) {
            return false;
        }
        for state in self.frames.values_mut() {
            state.last_activation_ms = None;
        }
        self.total_consumptions += 1;
        true
    }

    /// Resets all sticky and transient activation state on top-level document navigation.
    pub fn reset_for_navigation(&mut self) {
        self.frames.clear();
        self.frames
            .insert(Self::MAIN_FRAME_ID, FrameActivationState::default());
        self.recent_triggers.clear();
    }

    /// Returns `(total_activations, total_consumptions)` counters.
    pub fn counters(&self) -> (u64, u64) {
        (self.total_activations, self.total_consumptions)
    }
}

// ============================================================================
// Section 5: Fullscreen, Screen Orientation Lock & Auto-PiP (I-17..I-18)
// ============================================================================

/// W3C Fullscreen API `FullscreenNavigationUI` option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullscreenNavigationUi {
    Auto,
    Show,
    Hide,
}

impl FullscreenNavigationUi {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Show => "show",
            Self::Hide => "hide",
        }
    }

    pub fn from_str_opt(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "show" => Self::Show,
            "hide" => Self::Hide,
            _ => Self::Auto,
        }
    }
}

/// Entry on the W3C Fullscreen element stack (supports nested fullscreen elements).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FullscreenEntry {
    pub element_id: u64,
    pub navigation_ui: FullscreenNavigationUi,
    pub entered_at_ms: u64,
}

/// Computed Android `WindowInsetsController` / `WindowManager.LayoutParams` policy
/// derived from the current fullscreen & video playback state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AndroidSystemBarPolicy {
    pub hide_status_bar: bool,
    pub hide_navigation_bar: bool,
    pub immersive_sticky: bool,
    pub keep_screen_on: bool,
    pub layout_in_display_cutout_short_edges: bool,
}

impl AndroidSystemBarPolicy {
    /// Normal non-fullscreen Chrome browsing system bar policy.
    pub fn normal() -> Self {
        Self {
            hide_status_bar: false,
            hide_navigation_bar: false,
            immersive_sticky: false,
            keep_screen_on: false,
            layout_in_display_cutout_short_edges: false,
        }
    }
}

/// W3C Screen Orientation API `OrientationLockType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OrientationLockType {
    Any,
    Natural,
    Landscape,
    Portrait,
    PortraitPrimary,
    PortraitSecondary,
    LandscapePrimary,
    LandscapeSecondary,
}

impl OrientationLockType {
    /// Parses a W3C Screen Orientation lock string (`"portrait"`, `"landscape"`, etc.).
    pub fn from_w3c_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "any" => Some(Self::Any),
            "natural" => Some(Self::Natural),
            "landscape" => Some(Self::Landscape),
            "portrait" => Some(Self::Portrait),
            "portrait-primary" => Some(Self::PortraitPrimary),
            "portrait-secondary" => Some(Self::PortraitSecondary),
            "landscape-primary" => Some(Self::LandscapePrimary),
            "landscape-secondary" => Some(Self::LandscapeSecondary),
            _ => None,
        }
    }

    /// Returns the W3C Screen Orientation string identifier.
    pub fn as_w3c_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Natural => "natural",
            Self::Landscape => "landscape",
            Self::Portrait => "portrait",
            Self::PortraitPrimary => "portrait-primary",
            Self::PortraitSecondary => "portrait-secondary",
            Self::LandscapePrimary => "landscape-primary",
            Self::LandscapeSecondary => "landscape-secondary",
        }
    }

    /// Maps to Android's `android.content.pm.ActivityInfo.SCREEN_ORIENTATION_*` constant.
    pub fn to_android_activity_info_constant(self) -> i32 {
        match self {
            Self::Any => 4,                // SCREEN_ORIENTATION_SENSOR
            Self::Natural => -1,           // SCREEN_ORIENTATION_UNSPECIFIED
            Self::Landscape => 6,          // SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            Self::Portrait => 7,           // SCREEN_ORIENTATION_SENSOR_PORTRAIT
            Self::PortraitPrimary => 1,    // SCREEN_ORIENTATION_PORTRAIT
            Self::PortraitSecondary => 9,  // SCREEN_ORIENTATION_REVERSE_PORTRAIT
            Self::LandscapePrimary => 0,   // SCREEN_ORIENTATION_LANDSCAPE
            Self::LandscapeSecondary => 8, // SCREEN_ORIENTATION_REVERSE_LANDSCAPE
        }
    }
}

/// Live device orientation reported by Android `Display.getRotation()` and viewport size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenOrientationReading {
    pub orientation_type: OrientationLockType,
    pub angle_deg: u16,
    pub viewport_width_px: u32,
    pub viewport_height_px: u32,
}

impl Default for ScreenOrientationReading {
    fn default() -> Self {
        Self {
            orientation_type: OrientationLockType::PortraitPrimary,
            angle_deg: 0,
            viewport_width_px: 1080,
            viewport_height_px: 2400,
        }
    }
}

/// Errors returned by Fullscreen or Screen Orientation Lock operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FullscreenOrientationError {
    TransientActivationRequired,
    FullscreenRequiredForOrientationLock,
    OrientationLockUnsupported,
    NotInFullscreen,
    PipNotEligible(String),
}

impl fmt::Display for FullscreenOrientationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TransientActivationRequired => {
                write!(f, "transient user activation is required to enter fullscreen")
            }
            Self::FullscreenRequiredForOrientationLock => {
                write!(f, "document must be fullscreen before locking screen orientation")
            }
            Self::OrientationLockUnsupported => {
                write!(f, "requested orientation lock is unsupported")
            }
            Self::NotInFullscreen => write!(f, "document is not currently in fullscreen"),
            Self::PipNotEligible(reason) => write!(f, "PiP not eligible: {reason}"),
        }
    }
}

/// Android Picture-in-Picture (PiP) lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipState {
    Inactive,
    Active,
    Dismissed,
}

/// Remote media actions rendered inside the Android PiP window overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipRemoteAction {
    Play,
    Pause,
    Mute,
    Unmute,
    SeekBackward10s,
    SeekForward10s,
    Close,
}

impl PipRemoteAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Play => "play",
            Self::Pause => "pause",
            Self::Mute => "mute",
            Self::Unmute => "unmute",
            Self::SeekBackward10s => "seek_backward_10s",
            Self::SeekForward10s => "seek_forward_10s",
            Self::Close => "close",
        }
    }
}

/// Descriptor of the active video element tracked for Android O+ Auto-PiP eligibility.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActiveVideoPlayback {
    pub node_id: u64,
    pub is_playing: bool,
    pub has_video_track: bool,
    pub is_muted: bool,
    pub video_width: u32,
    pub video_height: u32,
    pub disable_picture_in_picture: bool,
    pub source_rect: FieldRect,
}

/// Parameters passed to Android's `PictureInPictureParams.Builder`.
#[derive(Debug, Clone, PartialEq)]
pub struct PipEnterParams {
    pub video_node_id: u64,
    pub aspect_ratio_num: u32,
    pub aspect_ratio_den: u32,
    pub source_rect: FieldRect,
    pub actions: Vec<PipRemoteAction>,
}

impl PipEnterParams {
    /// Serializes PiP entry parameters as JSON for Android Kotlin `PictureInPictureParams`.
    pub fn to_android_json(&self) -> String {
        let mut buf = JsonBuf::with_capacity(256);
        buf.push_char('{');
        buf.push_kv_u64("videoNodeId", self.video_node_id, false);
        buf.push_kv_u64("aspectRatioNum", self.aspect_ratio_num as u64, true);
        buf.push_kv_u64("aspectRatioDen", self.aspect_ratio_den as u64, true);
        buf.push_key("sourceRect", true);
        buf.push_char('{');
        buf.push_kv_f64("x", self.source_rect.x as f64, false);
        buf.push_kv_f64("y", self.source_rect.y as f64, true);
        buf.push_kv_f64("width", self.source_rect.width as f64, true);
        buf.push_kv_f64("height", self.source_rect.height as f64, true);
        buf.push_char('}');
        buf.push_key("actions", true);
        buf.push_char('[');
        for (i, act) in self.actions.iter().enumerate() {
            if i > 0 {
                buf.push_char(',');
            }
            buf.push_str_quoted(act.as_str());
        }
        buf.push_char(']');
        buf.push_char('}');
        buf.into_string()
    }
}

/// Action returned when the Android Activity transitions to background or foreground.
#[derive(Debug, Clone, PartialEq)]
pub enum PipLifecycleAction {
    None,
    EnterPip(PipEnterParams),
    ExitPipRestoreInline { video_node_id: u64 },
}

/// Clamps a video's `(width, height)` into Android's mandatory `PictureInPictureParams`
/// aspect-ratio range `[100/239, 239/100]` (`~0.4184` to `2.39`) and reduces via GCD.
pub fn clamp_android_pip_aspect_ratio(width: u32, height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (16, 9);
    }
    let ratio = (width as f64) / (height as f64);
    let (num, den) = if ratio > 2.39 {
        (239u32, 100u32)
    } else if ratio < (100.0 / 239.0) {
        (100u32, 239u32)
    } else {
        (width, height)
    };
    let g = gcd_u32(num, den).max(1);
    (num / g, den / g)
}

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a
}

/// Controller for W3C Fullscreen API, Screen Orientation Lock, Android immersive
/// system bars, and Android O+ Automatic Picture-in-Picture (`I-17`, `I-18`).
#[derive(Debug, Clone)]
pub struct FullscreenOrientationController {
    fullscreen_stack: Vec<FullscreenEntry>,
    orientation_lock: Option<OrientationLockType>,
    locked_during_fullscreen: bool,
    pub require_fullscreen_for_orientation_lock: bool,
    current_orientation: ScreenOrientationReading,
    pub auto_pip_enabled: bool,
    pip_state: PipState,
    active_video: Option<ActiveVideoPlayback>,
    active_pip_params: Option<PipEnterParams>,
    is_app_backgrounded: bool,
}

impl Default for FullscreenOrientationController {
    fn default() -> Self {
        Self::new()
    }
}

impl FullscreenOrientationController {
    /// Creates a new [`FullscreenOrientationController`] with Chrome Android defaults.
    pub fn new() -> Self {
        Self {
            fullscreen_stack: Vec::new(),
            orientation_lock: None,
            locked_during_fullscreen: false,
            require_fullscreen_for_orientation_lock: true,
            current_orientation: ScreenOrientationReading::default(),
            auto_pip_enabled: true,
            pip_state: PipState::Inactive,
            active_video: None,
            active_pip_params: None,
            is_app_backgrounded: false,
        }
    }

    /// Enters fullscreen for `element_id`. Caller must verify & consume transient user
    /// activation (or pass `has_transient_activation = true` from a trusted gesture).
    pub fn request_fullscreen(
        &mut self,
        element_id: u64,
        navigation_ui: FullscreenNavigationUi,
        has_transient_activation: bool,
        now_ms: u64,
    ) -> Result<AndroidSystemBarPolicy, FullscreenOrientationError> {
        if !has_transient_activation {
            return Err(FullscreenOrientationError::TransientActivationRequired);
        }
        // Avoid duplicate top entry for same element.
        if self.fullscreen_stack.last().map(|e| e.element_id) != Some(element_id) {
            self.fullscreen_stack.push(FullscreenEntry {
                element_id,
                navigation_ui,
                entered_at_ms: now_ms,
            });
        }
        Ok(self.system_bar_policy())
    }

    /// Exits the topmost fullscreen element. If the stack becomes empty and orientation
    /// was locked during fullscreen, automatically unlocks orientation per W3C spec.
    pub fn exit_fullscreen(&mut self) -> Result<AndroidSystemBarPolicy, FullscreenOrientationError> {
        if self.fullscreen_stack.pop().is_none() {
            return Err(FullscreenOrientationError::NotInFullscreen);
        }
        if self.fullscreen_stack.is_empty() && self.locked_during_fullscreen {
            self.orientation_lock = None;
            self.locked_during_fullscreen = false;
        }
        Ok(self.system_bar_policy())
    }

    /// Exits all nested fullscreen elements (e.g., on Escape, Back button, or navigation).
    pub fn exit_all_fullscreen(&mut self) -> AndroidSystemBarPolicy {
        self.fullscreen_stack.clear();
        if self.locked_during_fullscreen {
            self.orientation_lock = None;
            self.locked_during_fullscreen = false;
        }
        self.system_bar_policy()
    }

    /// Returns true if any element is currently in fullscreen.
    pub fn is_fullscreen(&self) -> bool {
        !self.fullscreen_stack.is_empty()
    }

    /// Returns the topmost fullscreen element ID (`document.fullscreenElement`).
    pub fn fullscreen_element(&self) -> Option<u64> {
        self.fullscreen_stack.last().map(|e| e.element_id)
    }

    /// Returns the depth of the nested fullscreen element stack.
    pub fn fullscreen_depth(&self) -> usize {
        self.fullscreen_stack.len()
    }

    /// Computes the current Android system bar / immersive mode policy.
    pub fn system_bar_policy(&self) -> AndroidSystemBarPolicy {
        let Some(top) = self.fullscreen_stack.last() else {
            let keep_on = self
                .active_video
                .as_ref()
                .map_or(false, |v| v.is_playing && v.has_video_track);
            return AndroidSystemBarPolicy {
                keep_screen_on: keep_on,
                ..AndroidSystemBarPolicy::normal()
            };
        };
        let hide_nav = matches!(
            top.navigation_ui,
            FullscreenNavigationUi::Auto | FullscreenNavigationUi::Hide
        );
        AndroidSystemBarPolicy {
            hide_status_bar: true,
            hide_navigation_bar: hide_nav,
            immersive_sticky: hide_nav,
            keep_screen_on: true,
            layout_in_display_cutout_short_edges: true,
        }
    }

    /// Locks the screen orientation (`screen.orientation.lock(type)`).
    /// Returns the Android `ActivityInfo.SCREEN_ORIENTATION_*` constant to apply.
    pub fn lock_orientation(
        &mut self,
        lock: OrientationLockType,
    ) -> Result<i32, FullscreenOrientationError> {
        if self.require_fullscreen_for_orientation_lock && !self.is_fullscreen() {
            return Err(FullscreenOrientationError::FullscreenRequiredForOrientationLock);
        }
        self.orientation_lock = Some(lock);
        if self.is_fullscreen() {
            self.locked_during_fullscreen = true;
        }
        Ok(lock.to_android_activity_info_constant())
    }

    /// Unlocks the screen orientation (`screen.orientation.unlock()`), returning
    /// `ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED (-1)`.
    pub fn unlock_orientation(&mut self) -> i32 {
        self.orientation_lock = None;
        self.locked_during_fullscreen = false;
        OrientationLockType::Natural.to_android_activity_info_constant()
    }

    /// Returns the active [`OrientationLockType`], if any.
    pub fn active_orientation_lock(&self) -> Option<OrientationLockType> {
        self.orientation_lock
    }

    /// Returns the effective Android `ActivityInfo.SCREEN_ORIENTATION_*` constant.
    pub fn effective_android_orientation(&self) -> i32 {
        self.orientation_lock
            .unwrap_or(OrientationLockType::Natural)
            .to_android_activity_info_constant()
    }

    /// Updates the live device orientation reading from Android `onConfigurationChanged`.
    pub fn update_device_orientation(&mut self, reading: ScreenOrientationReading) {
        self.current_orientation = reading;
    }

    /// Returns the current device [`ScreenOrientationReading`].
    pub fn current_orientation(&self) -> ScreenOrientationReading {
        self.current_orientation
    }

    /// Updates the currently playing video element tracked for Auto-PiP.
    pub fn update_active_video(&mut self, video: Option<ActiveVideoPlayback>) {
        self.active_video = video;
        if self.active_video.is_none() && self.pip_state == PipState::Active {
            self.pip_state = PipState::Inactive;
            self.active_pip_params = None;
        }
    }

    /// Evaluates whether the active video is eligible for Android O+ Auto-PiP.
    pub fn is_auto_pip_eligible(&self) -> bool {
        if !self.auto_pip_enabled || self.pip_state == PipState::Active {
            return false;
        }
        let Some(v) = &self.active_video else {
            return false;
        };
        v.is_playing
            && v.has_video_track
            && !v.disable_picture_in_picture
            && v.video_width >= 100
            && v.video_height >= 100
    }

    /// Builds [`PipEnterParams`] for an eligible active video.
    fn build_pip_params(video: &ActiveVideoPlayback) -> PipEnterParams {
        let (num, den) = clamp_android_pip_aspect_ratio(video.video_width, video.video_height);
        let play_pause = if video.is_playing {
            PipRemoteAction::Pause
        } else {
            PipRemoteAction::Play
        };
        let mute_toggle = if video.is_muted {
            PipRemoteAction::Unmute
        } else {
            PipRemoteAction::Mute
        };
        PipEnterParams {
            video_node_id: video.node_id,
            aspect_ratio_num: num,
            aspect_ratio_den: den,
            source_rect: video.source_rect,
            actions: vec![
                PipRemoteAction::SeekBackward10s,
                play_pause,
                PipRemoteAction::SeekForward10s,
                mute_toggle,
                PipRemoteAction::Close,
            ],
        }
    }

    /// Requests manual PiP entry (`video.requestPictureInPicture()`).
    pub fn request_manual_pip(
        &mut self,
        has_transient_activation: bool,
    ) -> Result<PipEnterParams, FullscreenOrientationError> {
        if !has_transient_activation {
            return Err(FullscreenOrientationError::TransientActivationRequired);
        }
        let Some(video) = self.active_video else {
            return Err(FullscreenOrientationError::PipNotEligible(
                "no active video element".to_string(),
            ));
        };
        if !video.has_video_track {
            return Err(FullscreenOrientationError::PipNotEligible(
                "media element has no video track".to_string(),
            ));
        }
        if video.disable_picture_in_picture {
            return Err(FullscreenOrientationError::PipNotEligible(
                "video has disablePictureInPicture attribute".to_string(),
            ));
        }
        let params = Self::build_pip_params(&video);
        self.pip_state = PipState::Active;
        self.active_pip_params = Some(params.clone());
        Ok(params)
    }

    /// Handles Android `onUserLeaveHint()` / app backgrounding: triggers Auto-PiP if eligible.
    pub fn on_app_backgrounded(&mut self) -> PipLifecycleAction {
        self.is_app_backgrounded = true;
        if self.is_auto_pip_eligible() {
            if let Some(video) = self.active_video {
                let params = Self::build_pip_params(&video);
                self.pip_state = PipState::Active;
                self.active_pip_params = Some(params.clone());
                return PipLifecycleAction::EnterPip(params);
            }
        }
        PipLifecycleAction::None
    }

    /// Handles Android `onResume()` / app foregrounding: restores inline playback from PiP.
    pub fn on_app_foregrounded(&mut self) -> PipLifecycleAction {
        self.is_app_backgrounded = false;
        if self.pip_state == PipState::Active {
            self.pip_state = PipState::Inactive;
            if let Some(params) = self.active_pip_params.take() {
                return PipLifecycleAction::ExitPipRestoreInline {
                    video_node_id: params.video_node_id,
                };
            }
        }
        PipLifecycleAction::None
    }

    /// Handles a user tap on a remote action button inside the Android PiP window.
    pub fn handle_pip_remote_action(&mut self, action: PipRemoteAction) -> bool {
        if self.pip_state != PipState::Active {
            return false;
        }
        match action {
            PipRemoteAction::Play => {
                if let Some(v) = self.active_video.as_mut() {
                    v.is_playing = true;
                }
            }
            PipRemoteAction::Pause => {
                if let Some(v) = self.active_video.as_mut() {
                    v.is_playing = false;
                }
            }
            PipRemoteAction::Mute => {
                if let Some(v) = self.active_video.as_mut() {
                    v.is_muted = true;
                }
            }
            PipRemoteAction::Unmute => {
                if let Some(v) = self.active_video.as_mut() {
                    v.is_muted = false;
                }
            }
            PipRemoteAction::Close => {
                self.pip_state = PipState::Dismissed;
                self.active_pip_params = None;
                if let Some(v) = self.active_video.as_mut() {
                    v.is_playing = false;
                }
            }
            PipRemoteAction::SeekBackward10s | PipRemoteAction::SeekForward10s => {}
        }
        true
    }

    /// Returns the current [`PipState`].
    pub fn pip_state(&self) -> PipState {
        self.pip_state
    }

    /// Returns whether the app is currently backgrounded.
    pub fn is_app_backgrounded(&self) -> bool {
        self.is_app_backgrounded
    }

    /// Resets fullscreen, orientation lock, and PiP on document navigation.
    pub fn reset_for_navigation(&mut self) {
        self.exit_all_fullscreen();
        self.unlock_orientation();
        self.active_video = None;
        self.active_pip_params = None;
        self.pip_state = PipState::Inactive;
    }
}

// ============================================================================
// Section 6: Safe-Area Insets, Tab Groups, Share Sheet & Tab UX (I-19..I-20)
// ============================================================================

/// CSS `@viewport` / `<meta name="viewport" content="viewport-fit=...">` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewportFit {
    Auto,
    Contain,
    Cover,
}

impl ViewportFit {
    pub fn from_meta_value(v: &str) -> Self {
        match v.trim().to_ascii_lowercase().as_str() {
            "contain" => Self::Contain,
            "cover" => Self::Cover,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Contain => "contain",
            Self::Cover => "cover",
        }
    }
}

/// Physical screen rounded corner radii (Android 12+ `WindowInsets.getRoundedCorner()`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RoundedCornerRadii {
    pub top_left_px: f32,
    pub top_right_px: f32,
    pub bottom_left_px: f32,
    pub bottom_right_px: f32,
}

/// Resolved CSS `env(safe-area-inset-*)` values in logical CSS pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CssSafeAreaInsets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

/// Android display cutout, system bar, and IME insets converted to CSS
/// `env(safe-area-inset-*)` values (`I-20`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SafeAreaInsets {
    /// Physical density (`DisplayMetrics.density`, e.g. 2.625 or 3.0).
    pub density: f32,
    /// Display cutout (notch / punch-hole / waterfall) physical pixel insets.
    pub cutout_top_px: f32,
    pub cutout_right_px: f32,
    pub cutout_bottom_px: f32,
    pub cutout_left_px: f32,
    /// System status bar and gesture/3-button navigation bar physical pixel insets.
    pub status_bar_top_px: f32,
    pub nav_bar_bottom_px: f32,
    pub nav_bar_left_px: f32,
    pub nav_bar_right_px: f32,
    /// Soft keyboard (IME) physical height in pixels (`0` when hidden).
    pub ime_bottom_px: f32,
    /// Physical screen rounded corners.
    pub rounded_corners: RoundedCornerRadii,
}

impl Default for SafeAreaInsets {
    fn default() -> Self {
        Self {
            density: 3.0,
            cutout_top_px: 0.0,
            cutout_right_px: 0.0,
            cutout_bottom_px: 0.0,
            cutout_left_px: 0.0,
            status_bar_top_px: 0.0,
            nav_bar_bottom_px: 0.0,
            nav_bar_left_px: 0.0,
            nav_bar_right_px: 0.0,
            ime_bottom_px: 0.0,
            rounded_corners: RoundedCornerRadii::default(),
        }
    }
}

impl SafeAreaInsets {
    /// Computes effective CSS `env(safe-area-inset-*)` values in logical CSS pixels
    /// for the given [`ViewportFit`] mode.
    ///
    /// When `viewport-fit=cover`, full cutout + system bar overlap is exposed via
    /// `env(safe-area-inset-*)`; in `auto`/`contain`, the WebView is already inset
    /// by the host chrome so CSS safe-area insets are zero.
    pub fn effective_css_insets(&self, viewport_fit: ViewportFit) -> CssSafeAreaInsets {
        if viewport_fit != ViewportFit::Cover {
            return CssSafeAreaInsets::default();
        }
        let d = self.density.max(0.5);
        CssSafeAreaInsets {
            top: self.cutout_top_px.max(self.status_bar_top_px) / d,
            right: self.cutout_right_px.max(self.nav_bar_right_px) / d,
            bottom: self.cutout_bottom_px.max(self.nav_bar_bottom_px) / d,
            left: self.cutout_left_px.max(self.nav_bar_left_px) / d,
        }
    }

    /// Returns true if the Android soft keyboard (IME) is currently visible.
    pub fn is_ime_visible(&self) -> bool {
        self.ime_bottom_px > 0.5
    }

    /// Computes the remaining visible viewport height in CSS pixels after subtracting
    /// the soft keyboard (`ime_bottom_px`) and bottom navigation bar.
    pub fn visible_viewport_height_css(&self, total_height_px: f32) -> f32 {
        let d = self.density.max(0.5);
        let bottom_occlusion = self.ime_bottom_px.max(self.nav_bar_bottom_px);
        ((total_height_px - bottom_occlusion).max(0.0)) / d
    }

    /// Formats CSS custom-property fallback declarations for `env(safe-area-inset-*)`.
    pub fn to_css_env_declarations(&self, viewport_fit: ViewportFit) -> String {
        let css = self.effective_css_insets(viewport_fit);
        format!(
            "--safe-area-inset-top:{:.2}px;--safe-area-inset-right:{:.2}px;--safe-area-inset-bottom:{:.2}px;--safe-area-inset-left:{:.2}px;",
            css.top, css.right, css.bottom, css.left
        )
    }
}

/// Chrome Android Material 3 Tab Group palette colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TabGroupColor {
    Grey,
    Blue,
    Red,
    Yellow,
    Green,
    Pink,
    Purple,
    Cyan,
    Orange,
}

impl TabGroupColor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Grey => "grey",
            Self::Blue => "blue",
            Self::Red => "red",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Pink => "pink",
            Self::Purple => "purple",
            Self::Cyan => "cyan",
            Self::Orange => "orange",
        }
    }

    /// Material 3 ARGB accent hex for light or dark Android theme.
    pub fn argb_hex(self, dark_theme: bool) -> u32 {
        match (self, dark_theme) {
            (Self::Grey, false) => 0xFF5F6368,
            (Self::Grey, true) => 0xFFDADCE0,
            (Self::Blue, false) => 0xFF1A73E8,
            (Self::Blue, true) => 0xFF8AB4F8,
            (Self::Red, false) => 0xFFD93025,
            (Self::Red, true) => 0xFFF28B82,
            (Self::Yellow, false) => 0xFFF9AB00,
            (Self::Yellow, true) => 0xFFFDD663,
            (Self::Green, false) => 0xFF188038,
            (Self::Green, true) => 0xFF81C995,
            (Self::Pink, false) => 0xFFD01884,
            (Self::Pink, true) => 0xFFFF8BCB,
            (Self::Purple, false) => 0xFF9334E6,
            (Self::Purple, true) => 0xFFC58AF9,
            (Self::Cyan, false) => 0xFF007B83,
            (Self::Cyan, true) => 0xFF78D9EC,
            (Self::Orange, false) => 0xFFE8710A,
            (Self::Orange, true) => 0xFFFCAD70,
        }
    }
}

/// A named, color-coded Chrome Android Tab Group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabGroup {
    pub id: u64,
    pub title: String,
    pub color: TabGroupColor,
    pub tab_ids: Vec<u64>,
    pub collapsed: bool,
    pub created_at_ms: u64,
}

/// Recently closed tab record for Chrome's "Undo close tab" snackbar & Recently Closed list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedTabRecord {
    pub tab_id: u64,
    pub url: String,
    pub title: String,
    pub group_id: Option<u64>,
    pub closed_at_ms: u64,
}

/// Manages Chrome Android Tab Groups, tab membership, reordering, and Undo-Close history.
#[derive(Debug, Clone)]
pub struct TabGroupManager {
    groups: Vec<TabGroup>,
    next_group_id: u64,
    closed_tabs: VecDeque<ClosedTabRecord>,
    max_closed_tabs: usize,
}

impl Default for TabGroupManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TabGroupManager {
    /// Creates a new [`TabGroupManager`] with a 25-entry undo-close stack.
    pub fn new() -> Self {
        Self {
            groups: Vec::new(),
            next_group_id: 1,
            closed_tabs: VecDeque::with_capacity(25),
            max_closed_tabs: 25,
        }
    }

    /// Creates a new tab group with the given initial tabs (removing them from any prior group).
    pub fn create_group(
        &mut self,
        title: impl Into<String>,
        color: TabGroupColor,
        initial_tab_ids: &[u64],
        now_ms: u64,
    ) -> u64 {
        for &tid in initial_tab_ids {
            self.remove_tab_from_any_group(tid);
        }
        let id = self.next_group_id;
        self.next_group_id += 1;
        let mut unique_tabs = Vec::with_capacity(initial_tab_ids.len());
        for &tid in initial_tab_ids {
            if !unique_tabs.contains(&tid) {
                unique_tabs.push(tid);
            }
        }
        self.groups.push(TabGroup {
            id,
            title: title.into(),
            color,
            tab_ids: unique_tabs,
            collapsed: false,
            created_at_ms: now_ms,
        });
        id
    }

    /// Adds a tab to an existing group (moving it out of any previous group).
    pub fn add_tab_to_group(&mut self, group_id: u64, tab_id: u64) -> bool {
        if !self.groups.iter().any(|g| g.id == group_id) {
            return false;
        }
        self.remove_tab_from_any_group(tab_id);
        if let Some(group) = self.groups.iter_mut().find(|g| g.id == group_id) {
            if !group.tab_ids.contains(&tab_id) {
                group.tab_ids.push(tab_id);
            }
            return true;
        }
        false
    }

    /// Removes `tab_id` from whichever group owns it, automatically pruning empty groups.
    pub fn remove_tab_from_any_group(&mut self, tab_id: u64) -> Option<u64> {
        let mut found_group = None;
        for group in &mut self.groups {
            if let Some(pos) = group.tab_ids.iter().position(|&t| t == tab_id) {
                group.tab_ids.remove(pos);
                found_group = Some(group.id);
                break;
            }
        }
        self.groups.retain(|g| !g.tab_ids.is_empty());
        found_group
    }

    /// Renames and/or recolors a tab group.
    pub fn update_group(
        &mut self,
        group_id: u64,
        new_title: Option<String>,
        new_color: Option<TabGroupColor>,
    ) -> bool {
        let Some(g) = self.groups.iter_mut().find(|g| g.id == group_id) else {
            return false;
        };
        if let Some(t) = new_title {
            g.title = t;
        }
        if let Some(c) = new_color {
            g.color = c;
        }
        true
    }

    /// Toggles or sets the collapsed state of a tab group in the strip/switcher.
    pub fn set_group_collapsed(&mut self, group_id: u64, collapsed: bool) -> bool {
        let Some(g) = self.groups.iter_mut().find(|g| g.id == group_id) else {
            return false;
        };
        g.collapsed = collapsed;
        true
    }

    /// Ungroups all tabs in `group_id` and removes the group.
    pub fn dissolve_group(&mut self, group_id: u64) -> Vec<u64> {
        if let Some(pos) = self.groups.iter().position(|g| g.id == group_id) {
            self.groups.remove(pos).tab_ids
        } else {
            Vec::new()
        }
    }

    /// Returns the [`TabGroup`] containing `tab_id`, if any.
    pub fn group_for_tab(&self, tab_id: u64) -> Option<&TabGroup> {
        self.groups.iter().find(|g| g.tab_ids.contains(&tab_id))
    }

    /// Returns all active tab groups.
    pub fn groups(&self) -> &[TabGroup] {
        &self.groups
    }

    /// Records a closed tab on the undo stack (removing it from its group).
    pub fn record_closed_tab(
        &mut self,
        tab_id: u64,
        url: impl Into<String>,
        title: impl Into<String>,
        now_ms: u64,
    ) {
        let group_id = self.remove_tab_from_any_group(tab_id);
        if self.closed_tabs.len() >= self.max_closed_tabs {
            self.closed_tabs.pop_front();
        }
        self.closed_tabs.push_back(ClosedTabRecord {
            tab_id,
            url: url.into(),
            title: title.into(),
            group_id,
            closed_at_ms: now_ms,
        });
    }

    /// Pops the most recently closed tab for "Undo close tab".
    pub fn pop_last_closed_tab(&mut self) -> Option<ClosedTabRecord> {
        self.closed_tabs.pop_back()
    }

    /// Returns the number of closed tabs available for undo.
    pub fn closed_tab_count(&self) -> usize {
        self.closed_tabs.len()
    }

    /// Serializes all tab groups as JSON for the Android Tab Switcher Grid.
    pub fn to_android_json(&self, dark_theme: bool) -> String {
        let mut buf = JsonBuf::with_capacity(256);
        buf.push_char('[');
        for (i, g) in self.groups.iter().enumerate() {
            if i > 0 {
                buf.push_char(',');
            }
            buf.push_char('{');
            buf.push_kv_u64("id", g.id, false);
            buf.push_kv_str("title", &g.title, true);
            buf.push_kv_str("color", g.color.as_str(), true);
            buf.push_kv_u64("argb", g.color.argb_hex(dark_theme) as u64, true);
            buf.push_kv_bool("collapsed", g.collapsed, true);
            buf.push_key("tabIds", true);
            buf.push_char('[');
            for (j, tid) in g.tab_ids.iter().enumerate() {
                if j > 0 {
                    buf.push_char(',');
                }
                buf.push_raw(&tid.to_string());
            }
            buf.push_char(']');
            buf.push_char('}');
        }
        buf.push_char(']');
        buf.into_string()
    }
}

/// File attachment for W3C Web Share API Level 2 (`navigator.share({ files })`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareFile {
    pub file_name: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub content_uri: String,
}

/// Input payload for W3C Web Share API (`navigator.share(data)`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShareData {
    pub title: Option<String>,
    pub text: Option<String>,
    pub url: Option<String>,
    pub files: Vec<ShareFile>,
}

/// Errors returned by W3C Web Share Level 2 validation & dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareError {
    TransientActivationRequired,
    EmptyShareData,
    InvalidUrlScheme,
    TooManyFiles { count: usize, max: usize },
    TotalFileSizeExceeded { total_bytes: u64, max_bytes: u64 },
    DisallowedFileType(String),
    ShareAlreadyInProgress,
}

impl fmt::Display for ShareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TransientActivationRequired => {
                write!(f, "NotAllowedError: navigator.share requires transient user activation")
            }
            Self::EmptyShareData => write!(f, "TypeError: ShareData has no title, text, url, or files"),
            Self::InvalidUrlScheme => write!(f, "TypeError: ShareData url must use http or https"),
            Self::TooManyFiles { count, max } => {
                write!(f, "NotAllowedError: {count} files exceeds max {max}")
            }
            Self::TotalFileSizeExceeded {
                total_bytes,
                max_bytes,
            } => write!(f, "NotAllowedError: {total_bytes} bytes exceeds max {max_bytes}"),
            Self::DisallowedFileType(t) => {
                write!(f, "NotAllowedError: sharing file type '{t}' is blocked for safety")
            }
            Self::ShareAlreadyInProgress => {
                write!(f, "InvalidStateError: another share sheet is already open")
            }
        }
    }
}

/// Android `Intent.ACTION_SEND` / `ACTION_SEND_MULTIPLE` payload emitted to Kotlin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareIntentPayload {
    pub share_id: u64,
    pub action: String,
    pub mime_type: String,
    pub extra_subject: Option<String>,
    pub extra_text: Option<String>,
    pub stream_uris: Vec<String>,
}

impl ShareIntentPayload {
    /// Serializes the Android Share Intent payload as JSON for JNI delivery.
    pub fn to_android_json(&self) -> String {
        let mut buf = JsonBuf::with_capacity(256);
        buf.push_char('{');
        buf.push_kv_u64("shareId", self.share_id, false);
        buf.push_kv_str("action", &self.action, true);
        buf.push_kv_str("mimeType", &self.mime_type, true);
        buf.push_kv_opt_str("extraSubject", self.extra_subject.as_deref(), true);
        buf.push_kv_opt_str("extraText", self.extra_text.as_deref(), true);
        buf.push_key("streamUris", true);
        buf.push_char('[');
        for (i, uri) in self.stream_uris.iter().enumerate() {
            if i > 0 {
                buf.push_char(',');
            }
            buf.push_str_quoted(uri);
        }
        buf.push_char(']');
        buf.push_char('}');
        buf.into_string()
    }
}

/// Coordinator for W3C Web Share API Level 2 & Android System Share Sheet (`I-19`).
#[derive(Debug, Clone)]
pub struct ShareSheetCoordinator {
    pub max_files: usize,
    pub max_total_bytes: u64,
    active_share_id: Option<u64>,
    next_share_id: u64,
    total_shares_completed: u64,
}

impl Default for ShareSheetCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl ShareSheetCoordinator {
    /// Creates a new [`ShareSheetCoordinator`] with Chrome Android limits (10 files, 50 MiB).
    pub fn new() -> Self {
        Self {
            max_files: 10,
            max_total_bytes: 50 * 1024 * 1024,
            active_share_id: None,
            next_share_id: 1,
            total_shares_completed: 0,
        }
    }

    /// Validates `data` per W3C Web Share Level 2 (`navigator.canShare(data)`).
    pub fn validate(&self, data: &ShareData) -> Result<(), ShareError> {
        let has_title = data.title.as_deref().map_or(false, |s| !s.is_empty());
        let has_text = data.text.as_deref().map_or(false, |s| !s.is_empty());
        let has_url = data.url.as_deref().map_or(false, |s| !s.is_empty());
        if !has_title && !has_text && !has_url && data.files.is_empty() {
            return Err(ShareError::EmptyShareData);
        }

        if let Some(url) = &data.url {
            if !url.is_empty() {
                let parsed = ParsedOrigin::parse(url).ok_or(ShareError::InvalidUrlScheme)?;
                if parsed.scheme != "http" && parsed.scheme != "https" {
                    return Err(ShareError::InvalidUrlScheme);
                }
            }
        }

        if data.files.len() > self.max_files {
            return Err(ShareError::TooManyFiles {
                count: data.files.len(),
                max: self.max_files,
            });
        }

        let mut total_bytes = 0u64;
        for file in &data.files {
            total_bytes = total_bytes.saturating_add(file.size_bytes);
            if !is_safe_share_file(&file.file_name, &file.mime_type) {
                return Err(ShareError::DisallowedFileType(file.mime_type.clone()));
            }
        }
        if total_bytes > self.max_total_bytes {
            return Err(ShareError::TotalFileSizeExceeded {
                total_bytes,
                max_bytes: self.max_total_bytes,
            });
        }
        Ok(())
    }

    /// Returns `true` if `data` can be shared via Android's share sheet (`navigator.canShare`).
    pub fn can_share(&self, data: &ShareData) -> bool {
        self.validate(data).is_ok()
    }

    /// Initiates a share sheet request, requiring transient user activation.
    pub fn request_share(
        &mut self,
        data: &ShareData,
        has_transient_activation: bool,
    ) -> Result<ShareIntentPayload, ShareError> {
        if !has_transient_activation {
            return Err(ShareError::TransientActivationRequired);
        }
        if self.active_share_id.is_some() {
            return Err(ShareError::ShareAlreadyInProgress);
        }
        self.validate(data)?;

        let share_id = self.next_share_id;
        self.next_share_id += 1;
        self.active_share_id = Some(share_id);

        let action = if data.files.len() > 1 {
            "android.intent.action.SEND_MULTIPLE"
        } else {
            "android.intent.action.SEND"
        };

        let mime_type = if data.files.is_empty() {
            "text/plain".to_string()
        } else if data.files.len() == 1 {
            data.files[0].mime_type.clone()
        } else {
            let first = &data.files[0].mime_type;
            if data.files.iter().all(|f| f.mime_type == *first) {
                first.clone()
            } else {
                "*/*".to_string()
            }
        };

        let combined_text = match (data.text.as_deref(), data.url.as_deref()) {
            (Some(t), Some(u)) if !t.is_empty() && !u.is_empty() => Some(format!("{t}\n{u}")),
            (Some(t), _) if !t.is_empty() => Some(t.to_string()),
            (_, Some(u)) if !u.is_empty() => Some(u.to_string()),
            _ => None,
        };

        Ok(ShareIntentPayload {
            share_id,
            action: action.to_string(),
            mime_type,
            extra_subject: data.title.clone(),
            extra_text: combined_text,
            stream_uris: data.files.iter().map(|f| f.content_uri.clone()).collect(),
        })
    }

    /// Marks the active share sheet as completed or dismissed by the user.
    pub fn complete_share(&mut self, share_id: u64, succeeded: bool) -> bool {
        if self.active_share_id != Some(share_id) {
            return false;
        }
        self.active_share_id = None;
        if succeeded {
            self.total_shares_completed += 1;
        }
        true
    }

    /// Returns whether a share sheet is currently open.
    pub fn is_share_in_progress(&self) -> bool {
        self.active_share_id.is_some()
    }

    /// Returns total completed share operations.
    pub fn total_shares_completed(&self) -> u64 {
        self.total_shares_completed
    }
}

/// Checks W3C Web Share Level 2 safe MIME & filename allowlist (blocks executables,
/// Android APKs, scripts, and HTML/SVG smuggling).
fn is_safe_share_file(file_name: &str, mime_type: &str) -> bool {
    let mime = mime_type.trim().to_ascii_lowercase();
    let lower_name = file_name.trim().to_ascii_lowercase();
    const BLOCKED_EXTS: &[&str] = &[
        ".apk", ".dex", ".so", ".exe", ".dll", ".bat", ".cmd", ".sh", ".js", ".mjs", ".html",
        ".htm", ".xhtml", ".svg", ".jar", ".msi", ".vbs", ".ps1",
    ];
    if BLOCKED_EXTS.iter().any(|ext| lower_name.ends_with(ext)) {
        return false;
    }
    const ALLOWED_PREFIXES: &[&str] = &[
        "image/png",
        "image/jpeg",
        "image/webp",
        "image/gif",
        "image/avif",
        "audio/",
        "video/",
        "text/plain",
        "text/csv",
        "application/pdf",
    ];
    ALLOWED_PREFIXES.iter().any(|p| mime.starts_with(p))
}

/// Pull-to-refresh gesture state machine for Android touch overscroll (`I-19`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullToRefreshState {
    Idle,
    Pulling,
    Armed,
    Refreshing,
}

/// Chrome Android pull-to-refresh overscroll controller with damped resistance curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PullToRefreshController {
    pub state: PullToRefreshState,
    pub pull_distance_px: f32,
    pub trigger_threshold_px: f32,
    pub max_pull_px: f32,
}

impl Default for PullToRefreshController {
    fn default() -> Self {
        Self::new(140.0, 260.0)
    }
}

impl PullToRefreshController {
    /// Creates a new [`PullToRefreshController`] with the given trigger and max pull distances.
    pub fn new(trigger_threshold_px: f32, max_pull_px: f32) -> Self {
        Self {
            state: PullToRefreshState::Idle,
            pull_distance_px: 0.0,
            trigger_threshold_px: trigger_threshold_px.max(40.0),
            max_pull_px: max_pull_px.max(trigger_threshold_px + 20.0),
        }
    }

    /// Feeds an overscroll delta at `scroll_y == 0.0`. Returns normalized progress in `[0.0, 1.0]`.
    pub fn on_overscroll_delta(&mut self, delta_y_px: f32, at_top_of_page: bool) -> f32 {
        if self.state == PullToRefreshState::Refreshing {
            return 1.0;
        }
        if !at_top_of_page || (self.state == PullToRefreshState::Idle && delta_y_px <= 0.0) {
            return 0.0;
        }
        // Apply rubber-band resistance as pull approaches max_pull_px.
        let resistance = 1.0 - (self.pull_distance_px / self.max_pull_px).clamp(0.0, 0.85);
        self.pull_distance_px =
            (self.pull_distance_px + delta_y_px * resistance).clamp(0.0, self.max_pull_px);
        if self.pull_distance_px <= 0.5 {
            self.state = PullToRefreshState::Idle;
        } else if self.pull_distance_px >= self.trigger_threshold_px {
            self.state = PullToRefreshState::Armed;
        } else {
            self.state = PullToRefreshState::Pulling;
        }
        (self.pull_distance_px / self.trigger_threshold_px).clamp(0.0, 1.0)
    }

    /// Completes the touch gesture; returns `true` if a page reload should be triggered.
    pub fn on_release(&mut self) -> bool {
        if self.state == PullToRefreshState::Armed {
            self.state = PullToRefreshState::Refreshing;
            self.pull_distance_px = self.trigger_threshold_px;
            true
        } else {
            self.state = PullToRefreshState::Idle;
            self.pull_distance_px = 0.0;
            false
        }
    }

    /// Resets the indicator after navigation/reload finishes.
    pub fn finish_refresh(&mut self) {
        self.state = PullToRefreshState::Idle;
        self.pull_distance_px = 0.0;
    }
}

/// Chrome Android top/bottom toolbar scroll-collapse controller (hides omnibox on
/// scroll down and reveals on scroll up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToolbarCollapseController {
    pub toolbar_height_px: f32,
    /// Current collapse offset in `[0.0, toolbar_height_px]` (`0.0` = fully visible).
    pub collapse_offset_px: f32,
    /// When true (e.g. omnibox focused, page loading, or tall viewport), toolbar stays pinned visible.
    pub pinned_visible: bool,
}

impl Default for ToolbarCollapseController {
    fn default() -> Self {
        Self::new(56.0)
    }
}

impl ToolbarCollapseController {
    pub fn new(toolbar_height_px: f32) -> Self {
        Self {
            toolbar_height_px: toolbar_height_px.max(1.0),
            collapse_offset_px: 0.0,
            pinned_visible: false,
        }
    }

    /// Updates toolbar collapse offset from a vertical scroll delta (`+` = scroll down / hide).
    pub fn on_scroll_delta(&mut self, dy_px: f32, scroll_y: f32) -> f32 {
        if self.pinned_visible || scroll_y <= 0.0 {
            self.collapse_offset_px = 0.0;
            return 0.0;
        }
        self.collapse_offset_px =
            (self.collapse_offset_px + dy_px).clamp(0.0, self.toolbar_height_px);
        self.collapse_offset_px
    }

    /// Snaps the toolbar to either fully visible (`0.0`) or fully hidden (`toolbar_height_px`)
    /// when a scroll gesture ends.
    pub fn on_scroll_end(&mut self) -> f32 {
        if self.pinned_visible {
            self.collapse_offset_px = 0.0;
            return 0.0;
        }
        if self.collapse_offset_px >= self.toolbar_height_px * 0.5 {
            self.collapse_offset_px = self.toolbar_height_px;
        } else {
            self.collapse_offset_px = 0.0;
        }
        self.collapse_offset_px
    }

    /// Returns normalized visibility ratio in `[0.0, 1.0]` (`1.0` = fully visible).
    pub fn visibility_ratio(&self) -> f32 {
        1.0 - (self.collapse_offset_px / self.toolbar_height_px).clamp(0.0, 1.0)
    }
}

/// Unified Android Tab UX coordinator combining Safe-Area Insets, Chrome Tab Groups,
/// Web Share Sheet, Pull-to-Refresh, and Toolbar Scroll Collapse (`I-19`, `I-20`).
#[derive(Debug, Clone)]
pub struct TabUxCoordinator {
    pub safe_area: SafeAreaInsets,
    pub viewport_fit: ViewportFit,
    pub tab_groups: TabGroupManager,
    pub share_sheet: ShareSheetCoordinator,
    pub pull_to_refresh: PullToRefreshController,
    pub toolbar_collapse: ToolbarCollapseController,
}

impl Default for TabUxCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl TabUxCoordinator {
    /// Creates a new [`TabUxCoordinator`] with Android mobile defaults.
    pub fn new() -> Self {
        Self {
            safe_area: SafeAreaInsets::default(),
            viewport_fit: ViewportFit::Auto,
            tab_groups: TabGroupManager::new(),
            share_sheet: ShareSheetCoordinator::new(),
            pull_to_refresh: PullToRefreshController::default(),
            toolbar_collapse: ToolbarCollapseController::default(),
        }
    }

    /// Updates safe-area insets from Android `WindowInsetsCompat`.
    pub fn update_safe_area(&mut self, insets: SafeAreaInsets) {
        self.safe_area = insets;
    }

    /// Updates the document's `<meta name="viewport" content="viewport-fit=...">` mode.
    pub fn set_viewport_fit(&mut self, fit: ViewportFit) {
        self.viewport_fit = fit;
    }

    /// Returns the currently active CSS `env(safe-area-inset-*)` values.
    pub fn effective_css_safe_area(&self) -> CssSafeAreaInsets {
        self.safe_area.effective_css_insets(self.viewport_fit)
    }
}

// ============================================================================
// Section 7: Unified AutofillMediaUxHub (Embedded in NirvanaEngine)
// ============================================================================

/// Unified coordinator for Phase 9/10 Part B (`F-13`, `I-03..I-08`, `I-14..I-20`,
/// `K-01..K-05`), embedded directly into [`crate::engine::NirvanaEngine`].
#[derive(Debug)]
pub struct AutofillMediaUxHub {
    pub autofill: AutofillEngine,
    pub credentials: CredentialManagerBridge,
    pub autoplay: AutoplayPolicyEngine,
    pub activation: UserActivationTracker,
    pub fullscreen: FullscreenOrientationController,
    pub tab_ux: TabUxCoordinator,
    current_origin: String,
}

impl Default for AutofillMediaUxHub {
    fn default() -> Self {
        Self::new()
    }
}

impl AutofillMediaUxHub {
    /// Creates a new [`AutofillMediaUxHub`] with all 6 subsystems initialized.
    pub fn new() -> Self {
        Self {
            autofill: AutofillEngine::new(),
            credentials: CredentialManagerBridge::new(),
            autoplay: AutoplayPolicyEngine::new(),
            activation: UserActivationTracker::new(),
            fullscreen: FullscreenOrientationController::new(),
            tab_ux: TabUxCoordinator::new(),
            current_origin: String::new(),
        }
    }

    /// Handles a committed top-level navigation to `origin` at `now_ms`:
    /// resets HTML user activation, exits fullscreen/orientation/PiP, aborts
    /// stale WebAuthn ceremonies for the previous origin, cancels any active
    /// autofill session, and records a visit in Chrome's Media Engagement Index.
    pub fn on_navigation_committed(&mut self, origin: &str, now_ms: u64) {
        let prev = std::mem::take(&mut self.current_origin);
        if !prev.is_empty() {
            self.credentials.abort_ceremonies_for_origin(&prev);
        }
        let norm = normalize_origin(origin);
        self.current_origin = norm.clone();
        self.activation.reset_for_navigation();
        self.fullscreen.reset_for_navigation();
        self.autofill.cancel_session();
        self.tab_ux.pull_to_refresh.finish_refresh();
        if !norm.is_empty() {
            self.autoplay.mei.record_visit(&norm, now_ms);
        }
    }

    /// Records a user activation gesture on `frame_id` at `now_ms`.
    pub fn notify_user_activation(
        &mut self,
        frame_id: u64,
        trigger: ActivationTrigger,
        now_ms: u64,
    ) -> bool {
        self.activation.notify_activation(frame_id, trigger, now_ms)
    }

    /// Evaluates whether autoplay is allowed for `origin` using the live sticky
    /// user activation state and Chrome's MEI / Autoplay Policy matrix.
    pub fn check_autoplay_allowed(
        &mut self,
        origin: &str,
        muted: bool,
        audio_only: bool,
        in_background: bool,
        now_ms: u64,
    ) -> AutoplayDecision {
        let req = AutoplayRequest {
            origin: origin.to_string(),
            muted,
            has_audio_track: true,
            audio_only,
            in_background,
            is_cross_origin_iframe: false,
            iframe_autoplay_delegated: false,
            is_pwa_installed: false,
            is_capturing_media: false,
            now_ms,
        };
        let sticky = self
            .activation
            .is_sticky_active(UserActivationTracker::MAIN_FRAME_ID);
        self.autoplay.evaluate(&req, sticky)
    }

    /// Requests fullscreen for `element_id`, consuming transient user activation
    /// on the main frame per W3C Fullscreen API.
    pub fn request_fullscreen(
        &mut self,
        element_id: u64,
        navigation_ui: FullscreenNavigationUi,
        now_ms: u64,
    ) -> Result<AndroidSystemBarPolicy, FullscreenOrientationError> {
        let consumed = self
            .activation
            .consume_transient_activation(UserActivationTracker::MAIN_FRAME_ID, now_ms);
        self.fullscreen
            .request_fullscreen(element_id, navigation_ui, consumed, now_ms)
    }

    /// Requests Android Share Sheet (`navigator.share(data)`), consuming transient
    /// user activation per W3C Web Share Level 2.
    pub fn request_web_share(
        &mut self,
        data: &ShareData,
        now_ms: u64,
    ) -> Result<ShareIntentPayload, ShareError> {
        let consumed = self
            .activation
            .consume_transient_activation(UserActivationTracker::MAIN_FRAME_ID, now_ms);
        self.tab_ux.share_sheet.request_share(data, consumed)
    }

    /// Handles Android Activity backgrounding (`onUserLeaveHint` / `onStop`).
    pub fn on_app_backgrounded(&mut self) -> PipLifecycleAction {
        self.fullscreen.on_app_backgrounded()
    }

    /// Handles Android Activity foregrounding (`onResume`).
    pub fn on_app_foregrounded(&mut self) -> PipLifecycleAction {
        self.fullscreen.on_app_foregrounded()
    }

    /// Exports a compact JSON diagnostic snapshot covering all 6 subsystems.
    pub fn snapshot_status_json(&self, now_ms: u64) -> String {
        let mut buf = JsonBuf::with_capacity(512);
        let act = self
            .activation
            .snapshot(UserActivationTracker::MAIN_FRAME_ID, now_ms);
        let (regs, asserts) = self.credentials.stats();
        let ap_tel = self.autoplay.telemetry();
        let css_insets = self.tab_ux.effective_css_safe_area();

        buf.push_char('{');
        buf.push_kv_str("origin", &self.current_origin, false);
        buf.push_kv_u64("autofillProfiles", self.autofill.profiles().len() as u64, true);
        buf.push_kv_u64("autofillCards", self.autofill.cards().len() as u64, true);
        buf.push_kv_u64("autofillFills", self.autofill.total_fills(), true);
        buf.push_kv_u64("webauthnRegistrations", regs, true);
        buf.push_kv_u64("webauthnAssertions", asserts, true);
        buf.push_kv_u64("webauthnActiveCeremonies", self.credentials.active_ceremony_count() as u64, true);
        buf.push_kv_bool("stickyActivation", act.has_been_active, true);
        buf.push_kv_bool("transientActivation", act.is_active, true);
        buf.push_kv_u64("autoplayChecks", ap_tel.total_checks, true);
        buf.push_kv_u64("autoplayAllowed", ap_tel.allowed_count, true);
        buf.push_kv_u64("autoplayBlocked", ap_tel.blocked_count, true);
        buf.push_kv_bool("isFullscreen", self.fullscreen.is_fullscreen(), true);
        buf.push_kv_i64("androidOrientation", self.fullscreen.effective_android_orientation() as i64, true);
        buf.push_kv_bool("isPipActive", self.fullscreen.pip_state() == PipState::Active, true);
        buf.push_kv_u64("tabGroupCount", self.tab_ux.tab_groups.groups().len() as u64, true);
        buf.push_kv_f64("safeAreaTopCss", css_insets.top as f64, true);
        buf.push_kv_f64("safeAreaBottomCss", css_insets.bottom as f64, true);
        buf.push_char('}');
        buf.into_string()
    }
}
