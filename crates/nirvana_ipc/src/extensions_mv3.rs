//! Sovereign Chrome Manifest V3 (MV3) Extensions Runtime for `nirvana_ipc`.
//!
//! Implements a complete, zero-unsafe, pure-Rust Chrome MV3 extension runtime:
//! - **Manifest V3 Parser & Validator**: Strict `manifest_version == 3` enforcement,
//!   deterministic 32-char `a`–`p` `ExtensionId` derivation (SHA-256 nibble encoding),
//!   Chrome Match Patterns (`*://*.example.com/*`, `<all_urls>`, `https://host/path*`),
//!   MV3 Content Security Policy validation (forbidding `unsafe-eval` and remote script
//!   origins), optional permission grant/revoke, and ephemeral background service worker
//!   lifecycle tracking.
//! - **`chrome.declarativeNetRequest` (DNR) Engine**: Static, Dynamic, and Session
//!   rulesets with priority-ordered evaluation, ABP/Chrome `urlFilter` matching,
//!   linear-time Thompson NFA `regexFilter` with capture-group `regexSubstitution`,
//!   `AllowAllRequests` frame-hierarchy allowlisting, `ModifyHeaders` merging
//!   (`Set`/`Append`/`Remove`), `Redirect` with `UrlTransform` & `QueryTransform`,
//!   `UpgradeScheme`, Chrome quota enforcement, and domain-indexed fast evaluation
//!   capable of 10,000+ rules.
//! - **Content Script Scheduler & Isolated-World Security Guard**: Static & dynamic
//!   content script scheduling across main frames and iframes (`DocumentStart`,
//!   `DocumentEnd`, `DocumentIdle`), `exclude_matches`, `include_globs`/`exclude_globs`,
//!   `all_frames`, `match_about_blank`, `match_origin_as_fallback`, and V8 Isolated World
//!   access-control enforcement (`ExecutionWorld::{Isolated, Main}`).
//! - **Extension Message Bus & Long-Lived `Port` Channels**: Structured-clone payload
//!   validation, one-shot `sendMessage` RPC with async `sendResponse`, long-lived
//!   bidirectional `MessagePort` channels with `onDisconnect` propagation on tab/frame
//!   navigation or extension teardown, and `externally_connectable` enforcement.
//! - **`chrome.storage` Areas (`local`, `sync`, `session`, `managed`)**: Exact Chrome
//!   byte/item quotas, `unlimitedStorage` override, sync write-rate limiting,
//!   `StorageAccessLevel` enforcement for `session`, `onChanged` change deltas, and
//!   CRC-32 protected binary snapshot persistence.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

use crate::downloads::Sha256;
use crate::protocol::{BinaryDecoder, BinaryEncoder, Crc32Hasher};

// ============================================================================
// Section 1: Error Model
// ============================================================================

/// Comprehensive error type for the Chrome Manifest V3 extensions runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mv3Error {
    /// Manifest JSON failed to parse or lacked required fields.
    InvalidManifest(String),
    /// Manifest specified a `manifest_version` other than `3`.
    UnsupportedManifestVersion(u32),
    /// Extension ID did not conform to the 32-char `a`–`p` format.
    InvalidExtensionId(String),
    /// Chrome match pattern syntax error.
    InvalidMatchPattern(String),
    /// Content Security Policy violated Manifest V3 security invariants.
    InvalidCsp(String),
    /// URL could not be parsed or had an unsupported format.
    InvalidUrl(String),
    /// Extension lacks a required API or host permission.
    PermissionDenied(String),
    /// Chrome quota limit was exceeded (DNR rules, storage bytes/items, etc.).
    QuotaExceeded {
        resource: String,
        limit: usize,
        attempted: usize,
    },
    /// DNR rule failed validation (bad condition, bad action, bad regex, etc.).
    RuleValidation(String),
    /// Duplicate rule ID within the same ruleset.
    DuplicateRuleId(u32),
    /// Referenced DNR rule was not found.
    RuleNotFound(u32),
    /// Referenced DNR ruleset was not found.
    RulesetNotFound(String),
    /// Extension is not installed in the registry.
    ExtensionNotFound(String),
    /// Extension with the same ID is already installed.
    ExtensionAlreadyInstalled(String),
    /// Operation requires the extension to be enabled.
    ExtensionDisabled(String),
    /// Message port is already disconnected.
    PortDisconnected(u64),
    /// Referenced message port does not exist.
    PortNotFound(u64),
    /// Isolated-world security boundary was violated.
    IsolatedWorldViolation(String),
    /// JSON parsing error with byte offset.
    JsonParseError { offset: usize, message: String },
    /// Storage operation error (read-only area, rate limit, access level).
    StorageError(String),
    /// Message bus routing or payload error.
    MessageError(String),
    /// Content script registration or injection error.
    ContentScriptError(String),
    /// Regex compilation or execution limit error.
    RegexError(String),
    /// Binary serialization or checksum verification error.
    SerializationError(String),
}

impl fmt::Display for Mv3Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidManifest(msg) => write!(f, "invalid MV3 manifest: {msg}"),
            Self::UnsupportedManifestVersion(v) => {
                write!(f, "unsupported manifest_version {v}: Manifest V3 requires version 3")
            }
            Self::InvalidExtensionId(id) => {
                write!(f, "invalid extension id '{id}': expected 32 lowercase chars in a..=p")
            }
            Self::InvalidMatchPattern(msg) => write!(f, "invalid match pattern: {msg}"),
            Self::InvalidCsp(msg) => write!(f, "invalid MV3 CSP: {msg}"),
            Self::InvalidUrl(msg) => write!(f, "invalid URL: {msg}"),
            Self::PermissionDenied(msg) => write!(f, "permission denied: {msg}"),
            Self::QuotaExceeded {
                resource,
                limit,
                attempted,
            } => write!(
                f,
                "quota exceeded for {resource}: attempted {attempted}, limit {limit}"
            ),
            Self::RuleValidation(msg) => write!(f, "DNR rule validation failed: {msg}"),
            Self::DuplicateRuleId(id) => write!(f, "duplicate DNR rule id {id}"),
            Self::RuleNotFound(id) => write!(f, "DNR rule id {id} not found"),
            Self::RulesetNotFound(id) => write!(f, "DNR ruleset '{id}' not found"),
            Self::ExtensionNotFound(id) => write!(f, "extension '{id}' not found"),
            Self::ExtensionAlreadyInstalled(id) => {
                write!(f, "extension '{id}' is already installed")
            }
            Self::ExtensionDisabled(id) => write!(f, "extension '{id}' is disabled"),
            Self::PortDisconnected(id) => write!(f, "message port {id} is disconnected"),
            Self::PortNotFound(id) => write!(f, "message port {id} not found"),
            Self::IsolatedWorldViolation(msg) => {
                write!(f, "isolated-world security violation: {msg}")
            }
            Self::JsonParseError { offset, message } => {
                write!(f, "JSON parse error at byte {offset}: {message}")
            }
            Self::StorageError(msg) => write!(f, "storage error: {msg}"),
            Self::MessageError(msg) => write!(f, "message bus error: {msg}"),
            Self::ContentScriptError(msg) => write!(f, "content script error: {msg}"),
            Self::RegexError(msg) => write!(f, "regex error: {msg}"),
            Self::SerializationError(msg) => write!(f, "serialization error: {msg}"),
        }
    }
}

impl std::error::Error for Mv3Error {}

/// Convenience result alias for the MV3 runtime.
pub type Mv3Result<T> = Result<T, Mv3Error>;

// ============================================================================
// Section 2: Structured JSON Value (`Mv3Value`), RFC 8259 Parser & Serializer
// ============================================================================

/// Maximum nesting depth allowed when parsing JSON or validating structured-clone payloads.
pub const MAX_JSON_NESTING_DEPTH: usize = 64;

/// Dynamic JSON/structured-clone value used across manifests, `chrome.storage`,
/// and extension message passing (`sendMessage` / `Port::post_message`).
#[derive(Debug, Clone, PartialEq)]
pub enum Mv3Value {
    Null,
    Bool(bool),
    Integer(i64),
    Number(f64),
    String(String),
    Array(Vec<Mv3Value>),
    Object(BTreeMap<String, Mv3Value>),
}

impl Eq for Mv3Value {}

impl Mv3Value {
    /// Parses an RFC 8259 JSON string into an `Mv3Value`.
    pub fn parse_json(input: &str) -> Mv3Result<Self> {
        let mut parser = JsonParser::new(input);
        let value = parser.parse_value(0)?;
        parser.skip_whitespace();
        if !parser.is_eof() {
            return Err(Mv3Error::JsonParseError {
                offset: parser.pos,
                message: "unexpected trailing tokens after JSON value".to_string(),
            });
        }
        Ok(value)
    }

    /// Serializes this value into compact canonical RFC 8259 JSON.
    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    /// Computes the exact serialized JSON byte length (used by `chrome.storage`
    /// and message bus payload quota enforcement).
    pub fn json_byte_len(&self) -> usize {
        self.to_json_string().len()
    }

    /// Validates whether this value is safe for Chrome's structured-clone IPC
    /// (no non-finite floats, nesting within `MAX_JSON_NESTING_DEPTH`).
    pub fn validate_structured_clone(&self) -> Mv3Result<()> {
        self.validate_depth(0)
    }

    fn validate_depth(&self, depth: usize) -> Mv3Result<()> {
        if depth > MAX_JSON_NESTING_DEPTH {
            return Err(Mv3Error::MessageError(format!(
                "structured-clone nesting depth exceeded {MAX_JSON_NESTING_DEPTH}"
            )));
        }
        match self {
            Self::Number(n) => {
                if !n.is_finite() {
                    return Err(Mv3Error::MessageError(
                        "non-finite float cannot be serialized in JSON/IPC".to_string(),
                    ));
                }
                Ok(())
            }
            Self::Array(items) => {
                for item in items {
                    item.validate_depth(depth + 1)?;
                }
                Ok(())
            }
            Self::Object(map) => {
                for v in map.values() {
                    v.validate_depth(depth + 1)?;
                }
                Ok(())
            }
            Self::Null | Self::Bool(_) | Self::Integer(_) | Self::String(_) => Ok(()),
        }
    }

    /// Returns `Some(&str)` if this value is a `String`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns `Some(bool)` if this value is a `Bool`.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Returns `Some(i64)` if this value is an `Integer` or integral `Number`.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Integer(i) => Some(*i),
            Self::Number(n) if n.is_finite() && n.fract() == 0.0 => Some(*n as i64),
            _ => None,
        }
    }

    /// Returns `Some(u32)` if this value is a non-negative integer fitting in `u32`.
    pub fn as_u32(&self) -> Option<u32> {
        self.as_i64().and_then(|v| u32::try_from(v).ok())
    }

    /// Returns `Some(&[Mv3Value])` if this value is an `Array`.
    pub fn as_array(&self) -> Option<&[Mv3Value]> {
        match self {
            Self::Array(arr) => Some(arr.as_slice()),
            _ => None,
        }
    }

    /// Returns `Some(&BTreeMap<String, Mv3Value>)` if this value is an `Object`.
    pub fn as_object(&self) -> Option<&BTreeMap<String, Mv3Value>> {
        match self {
            Self::Object(obj) => Some(obj),
            _ => None,
        }
    }

    /// Looks up a field in an `Object` value.
    pub fn get(&self, key: &str) -> Option<&Mv3Value> {
        self.as_object().and_then(|obj| obj.get(key))
    }

    /// Helper to construct a string `Mv3Value`.
    pub fn string(s: impl Into<String>) -> Self {
        Self::String(s.into())
    }

    /// Helper to construct an object `Mv3Value` from key-value pairs.
    pub fn object(entries: impl IntoIterator<Item = (impl Into<String>, Mv3Value)>) -> Self {
        let mut map = BTreeMap::new();
        for (k, v) in entries {
            map.insert(k.into(), v);
        }
        Self::Object(map)
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Integer(i) => {
                use std::fmt::Write as _;
                let _ = write!(out, "{i}");
            }
            Self::Number(n) => {
                if !n.is_finite() {
                    out.push_str("null");
                } else {
                    use std::fmt::Write as _;
                    let _ = write!(out, "{n}");
                }
            }
            Self::String(s) => write_json_escaped_str(s, out),
            Self::Array(items) => {
                out.push('[');
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            Self::Object(map) => {
                out.push('{');
                for (idx, (k, v)) in map.iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    write_json_escaped_str(k, out);
                    out.push(':');
                    v.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

fn write_json_escaped_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    src: &'a str,
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            src,
            pos: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_whitespace(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Mv3Result<Mv3Value> {
        if depth > MAX_JSON_NESTING_DEPTH {
            return Err(Mv3Error::JsonParseError {
                offset: self.pos,
                message: format!("JSON nesting exceeded {MAX_JSON_NESTING_DEPTH}"),
            });
        }
        self.skip_whitespace();
        let b = self.peek().ok_or_else(|| Mv3Error::JsonParseError {
            offset: self.pos,
            message: "unexpected end of input".to_string(),
        })?;
        match b {
            b'n' => self.parse_null(),
            b't' | b'f' => self.parse_bool(),
            b'"' => self.parse_string().map(Mv3Value::String),
            b'[' => self.parse_array(depth),
            b'{' => self.parse_object(depth),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(Mv3Error::JsonParseError {
                offset: self.pos,
                message: format!("unexpected byte 0x{b:02x}"),
            }),
        }
    }

    fn parse_null(&mut self) -> Mv3Result<Mv3Value> {
        if self.src[self.pos..].starts_with("null") {
            self.pos += 4;
            Ok(Mv3Value::Null)
        } else {
            Err(Mv3Error::JsonParseError {
                offset: self.pos,
                message: "expected 'null'".to_string(),
            })
        }
    }

    fn parse_bool(&mut self) -> Mv3Result<Mv3Value> {
        if self.src[self.pos..].starts_with("true") {
            self.pos += 4;
            Ok(Mv3Value::Bool(true))
        } else if self.src[self.pos..].starts_with("false") {
            self.pos += 5;
            Ok(Mv3Value::Bool(false))
        } else {
            Err(Mv3Error::JsonParseError {
                offset: self.pos,
                message: "expected 'true' or 'false'".to_string(),
            })
        }
    }

    fn parse_string(&mut self) -> Mv3Result<String> {
        if self.peek() != Some(b'"') {
            return Err(Mv3Error::JsonParseError {
                offset: self.pos,
                message: "expected '\"'".to_string(),
            });
        }
        self.pos += 1;
        let mut out = String::new();
        while !self.is_eof() {
            let b = self.bytes[self.pos];
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = self.peek().ok_or_else(|| Mv3Error::JsonParseError {
                        offset: self.pos,
                        message: "unterminated escape sequence".to_string(),
                    })?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\x08'),
                        b'f' => out.push('\x0c'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                // High surrogate: require \uXXXX low surrogate
                                if !self.src[self.pos..].starts_with("\\u") {
                                    return Err(Mv3Error::JsonParseError {
                                        offset: self.pos,
                                        message: "unpaired high UTF-16 surrogate".to_string(),
                                    });
                                }
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(Mv3Error::JsonParseError {
                                        offset: self.pos,
                                        message: "invalid low UTF-16 surrogate".to_string(),
                                    });
                                }
                                let combined = 0x10000
                                    + (((u32::from(code) - 0xD800) << 10)
                                        | (u32::from(low) - 0xDC00));
                                let ch = char::from_u32(combined).ok_or_else(|| {
                                    Mv3Error::JsonParseError {
                                        offset: self.pos,
                                        message: "invalid Unicode scalar value".to_string(),
                                    }
                                })?;
                                out.push(ch);
                            } else if (0xDC00..=0xDFFF).contains(&code) {
                                return Err(Mv3Error::JsonParseError {
                                    offset: self.pos,
                                    message: "unexpected low UTF-16 surrogate".to_string(),
                                });
                            } else {
                                let ch = char::from_u32(u32::from(code)).ok_or_else(|| {
                                    Mv3Error::JsonParseError {
                                        offset: self.pos,
                                        message: "invalid Unicode escape".to_string(),
                                    }
                                })?;
                                out.push(ch);
                            }
                        }
                        _ => {
                            return Err(Mv3Error::JsonParseError {
                                offset: self.pos - 1,
                                message: format!("invalid escape char 0x{esc:02x}"),
                            });
                        }
                    }
                }
                0x00..=0x1F => {
                    return Err(Mv3Error::JsonParseError {
                        offset: self.pos,
                        message: "unescaped control character in JSON string".to_string(),
                    });
                }
                _ => {
                    let ch = self.src[self.pos..].chars().next().ok_or_else(|| {
                        Mv3Error::JsonParseError {
                            offset: self.pos,
                            message: "invalid UTF-8 in JSON string".to_string(),
                        }
                    })?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        Err(Mv3Error::JsonParseError {
            offset: self.pos,
            message: "unterminated JSON string".to_string(),
        })
    }

    fn parse_hex4(&mut self) -> Mv3Result<u16> {
        if self.pos + 4 > self.bytes.len() {
            return Err(Mv3Error::JsonParseError {
                offset: self.pos,
                message: "incomplete \\uXXXX escape".to_string(),
            });
        }
        let hex_str = &self.src[self.pos..self.pos + 4];
        let val = u16::from_str_radix(hex_str, 16).map_err(|_| Mv3Error::JsonParseError {
            offset: self.pos,
            message: format!("invalid hex escape '{hex_str}'"),
        })?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_number(&mut self) -> Mv3Result<Mv3Value> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
            }
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => {
                return Err(Mv3Error::JsonParseError {
                    offset: self.pos,
                    message: "invalid number".to_string(),
                });
            }
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(Mv3Error::JsonParseError {
                    offset: self.pos,
                    message: "expected digit after decimal point".to_string(),
                });
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(Mv3Error::JsonParseError {
                    offset: self.pos,
                    message: "expected digit in exponent".to_string(),
                });
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let slice = &self.src[start..self.pos];
        if !is_float
            && let Ok(i) = slice.parse::<i64>() {
                return Ok(Mv3Value::Integer(i));
            }
        let f = slice.parse::<f64>().map_err(|_| Mv3Error::JsonParseError {
            offset: start,
            message: format!("invalid numeric literal '{slice}'"),
        })?;
        if !f.is_finite() {
            return Err(Mv3Error::JsonParseError {
                offset: start,
                message: format!("non-finite numeric literal '{slice}'"),
            });
        }
        Ok(Mv3Value::Number(f))
    }

    fn parse_array(&mut self, depth: usize) -> Mv3Result<Mv3Value> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Mv3Value::Array(items));
        }
        loop {
            let val = self.parse_value(depth + 1)?;
            items.push(val);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Mv3Value::Array(items));
                }
                _ => {
                    return Err(Mv3Error::JsonParseError {
                        offset: self.pos,
                        message: "expected ',' or ']' in array".to_string(),
                    });
                }
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Mv3Result<Mv3Value> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Mv3Value::Object(map));
        }
        loop {
            self.skip_whitespace();
            let key = self.parse_string()?;
            self.skip_whitespace();
            if self.peek() != Some(b':') {
                return Err(Mv3Error::JsonParseError {
                    offset: self.pos,
                    message: "expected ':' after object key".to_string(),
                });
            }
            self.pos += 1;
            let val = self.parse_value(depth + 1)?;
            map.insert(key, val);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Mv3Value::Object(map));
                }
                _ => {
                    return Err(Mv3Error::JsonParseError {
                        offset: self.pos,
                        message: "expected ',' or '}' in object".to_string(),
                    });
                }
            }
        }
    }
}

// ============================================================================
// Section 3: Deterministic 32-char a–p `ExtensionId`
// ============================================================================

/// Chrome-compatible 32-character Extension ID using the lowercase `a`–`p`
/// alphabet (base-16 encoding of the first 16 bytes of SHA-256 of the key).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExtensionId(String);

impl ExtensionId {
    /// Expected length of every Chrome extension ID.
    pub const LEN: usize = 32;

    /// Derives a deterministic 32-character `a`–`p` `ExtensionId` from raw public
    /// key bytes (matches Chromium's `crx_file::id_util::GenerateId`).
    pub fn from_public_key_bytes(key_bytes: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(key_bytes);
        let digest = hasher.finalize();
        let mut out = String::with_capacity(Self::LEN);
        for &byte in &digest[..16] {
            let hi = (byte >> 4) & 0x0f;
            let lo = byte & 0x0f;
            out.push((b'a' + hi) as char);
            out.push((b'a' + lo) as char);
        }
        Self(out)
    }

    /// Derives a deterministic `ExtensionId` from a canonical UTF-8 identifier
    /// (such as an unpacked installation path or manifest key string).
    pub fn from_seed(seed: &str) -> Self {
        Self::from_public_key_bytes(seed.as_bytes())
    }

    /// Parses and validates an existing 32-char `a`–`p` extension ID string.
    pub fn parse(raw: &str) -> Mv3Result<Self> {
        if raw.len() != Self::LEN || !raw.bytes().all(|b| (b'a'..=b'p').contains(&b)) {
            return Err(Mv3Error::InvalidExtensionId(raw.to_string()));
        }
        Ok(Self(raw.to_string()))
    }

    /// Returns the underlying 32-char string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the `chrome-extension://<id>` origin string for this extension.
    pub fn origin(&self) -> String {
        format!("chrome-extension://{}", self.0)
    }

    /// Resolves an extension-relative resource path to `chrome-extension://<id>/<path>`.
    pub fn resolve_resource_url(&self, resource_path: &str) -> String {
        let trimmed = resource_path.trim_start_matches('/');
        format!("chrome-extension://{}/{}", self.0, trimmed)
    }
}

impl fmt::Display for ExtensionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

// ============================================================================
// Section 4: Extension URL Parser & Site/Domain Helpers
// ============================================================================

/// Parsed URL representation optimized for Chrome Match Patterns, DNR rules,
/// URL transforms, and first-party/third-party site isolation checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedExtensionUrl {
    pub raw: String,
    pub scheme: String,
    pub username: String,
    pub password: String,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

impl ParsedExtensionUrl {
    /// Parses a URL string into its normalized components.
    pub fn parse(input: &str) -> Mv3Result<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(Mv3Error::InvalidUrl("empty URL".to_string()));
        }

        let colon_pos = trimmed.find(':').ok_or_else(|| {
            Mv3Error::InvalidUrl(format!("missing scheme in URL '{trimmed}'"))
        })?;
        let scheme = trimmed[..colon_pos].to_ascii_lowercase();
        if scheme.is_empty()
            || !scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            || !scheme.as_bytes()[0].is_ascii_alphabetic()
        {
            return Err(Mv3Error::InvalidUrl(format!(
                "invalid scheme '{scheme}' in URL '{trimmed}'"
            )));
        }

        let rest = &trimmed[colon_pos + 1..];

        // Extract fragment first
        let (before_frag, fragment) = match rest.find('#') {
            Some(idx) => (&rest[..idx], Some(rest[idx + 1..].to_string())),
            None => (rest, None),
        };

        // Extract query
        let (before_query, query) = match before_frag.find('?') {
            Some(idx) => (&before_frag[..idx], Some(before_frag[idx + 1..].to_string())),
            None => (before_frag, None),
        };

        // Hierarchical scheme with `//`
        if let Some(after_slashes) = before_query.strip_prefix("//") {
            let (authority, path_raw) = match after_slashes.find('/') {
                Some(idx) => (&after_slashes[..idx], &after_slashes[idx..]),
                None => (after_slashes, "/"),
            };

            let (userinfo, hostport) = match authority.rfind('@') {
                Some(idx) => (&authority[..idx], &authority[idx + 1..]),
                None => ("", authority),
            };
            let (username, password) = if userinfo.is_empty() {
                (String::new(), String::new())
            } else {
                match userinfo.find(':') {
                    Some(idx) => (userinfo[..idx].to_string(), userinfo[idx + 1..].to_string()),
                    None => (userinfo.to_string(), String::new()),
                }
            };

            let (host, port) = parse_host_and_port(hostport, &scheme)?;
            let path = if path_raw.is_empty() {
                "/".to_string()
            } else {
                path_raw.to_string()
            };

            let mut parsed = Self {
                raw: String::new(),
                scheme,
                username,
                password,
                host,
                port,
                path,
                query,
                fragment,
            };
            parsed.raw = parsed.to_url_string();
            Ok(parsed)
        } else {
            // Non-hierarchical schemes like `about:blank`, `data:...`, `urn:...`
            let path = before_query.to_string();
            let mut parsed = Self {
                raw: String::new(),
                scheme,
                username: String::new(),
                password: String::new(),
                host: String::new(),
                port: None,
                path,
                query,
                fragment,
            };
            parsed.raw = parsed.to_url_string();
            Ok(parsed)
        }
    }

    /// Reconstructs the canonical URL string from its components.
    pub fn to_url_string(&self) -> String {
        let mut out = String::with_capacity(64);
        out.push_str(&self.scheme);
        out.push(':');
        if self.is_hierarchical() {
            out.push_str("//");
            if !self.username.is_empty() || !self.password.is_empty() {
                out.push_str(&self.username);
                if !self.password.is_empty() {
                    out.push(':');
                    out.push_str(&self.password);
                }
                out.push('@');
            }
            out.push_str(&self.host);
            if let Some(p) = self.port
                && default_port_for_scheme(&self.scheme) != Some(p) {
                    use std::fmt::Write as _;
                    let _ = write!(out, ":{p}");
                }
            if self.path.is_empty() {
                out.push('/');
            } else {
                out.push_str(&self.path);
            }
        } else {
            out.push_str(&self.path);
        }
        if let Some(ref q) = self.query {
            out.push('?');
            out.push_str(q);
        }
        if let Some(ref f) = self.fragment {
            out.push('#');
            out.push_str(f);
        }
        out
    }

    /// Returns whether this URL uses a hierarchical `scheme://authority/path` layout.
    pub fn is_hierarchical(&self) -> bool {
        matches!(
            self.scheme.as_str(),
            "http" | "https" | "ftp" | "ws" | "wss" | "file" | "chrome-extension" | "chrome"
        ) || !self.host.is_empty()
    }

    /// Returns the path plus optional `?query` (used by Chrome match-pattern path matching).
    pub fn path_and_query(&self) -> String {
        match &self.query {
            Some(q) => format!("{}?{q}", self.path),
            None => self.path.clone(),
        }
    }

    /// Returns the serialized origin (`scheme://host[:port]`) or `"null"` for opaque origins.
    pub fn origin(&self) -> String {
        if !self.is_hierarchical() || self.host.is_empty() {
            return "null".to_string();
        }
        match self.port {
            Some(p) if default_port_for_scheme(&self.scheme) != Some(p) => {
                format!("{}://{}:{p}", self.scheme, self.host)
            }
            _ => format!("{}://{}", self.scheme, self.host),
        }
    }

    /// Returns the effective port (explicit or scheme default).
    pub fn effective_port(&self) -> Option<u16> {
        self.port.or_else(|| default_port_for_scheme(&self.scheme))
    }

    /// Returns true if `self.host` equals `domain` or is a strict subdomain of `domain`.
    pub fn domain_matches(&self, domain: &str) -> bool {
        host_matches_domain(&self.host, domain)
    }

    /// Returns the registrable site (eTLD+1 approximation) for first-party/third-party checks.
    pub fn registrable_site(&self) -> String {
        registrable_domain(&self.host)
    }

    /// Returns true if this URL and `other` share the same registrable site.
    pub fn is_same_site(&self, other: &Self) -> bool {
        if self.host.is_empty() || other.host.is_empty() {
            return false;
        }
        self.registrable_site() == other.registrable_site()
    }
}

fn default_port_for_scheme(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

fn parse_host_and_port(hostport: &str, scheme: &str) -> Mv3Result<(String, Option<u16>)> {
    if hostport.is_empty() {
        if scheme == "file" {
            return Ok((String::new(), None));
        }
        return Err(Mv3Error::InvalidUrl(format!(
            "missing host for scheme '{scheme}'"
        )));
    }
    // IPv6 literal `[::1]:8080`
    if let Some(rest) = hostport.strip_prefix('[') {
        let close = rest.find(']').ok_or_else(|| {
            Mv3Error::InvalidUrl(format!("unclosed IPv6 bracket in '{hostport}'"))
        })?;
        let host = format!("[{}]", rest[..close].to_ascii_lowercase());
        let after = &rest[close + 1..];
        let port = if after.is_empty() {
            None
        } else if let Some(port_str) = after.strip_prefix(':') {
            let p = port_str.parse::<u16>().map_err(|_| {
                Mv3Error::InvalidUrl(format!("invalid port '{port_str}' in '{hostport}'"))
            })?;
            Some(p)
        } else {
            return Err(Mv3Error::InvalidUrl(format!(
                "unexpected characters after IPv6 host in '{hostport}'"
            )));
        };
        return Ok((host, port));
    }

    match hostport.rfind(':') {
        Some(idx) => {
            let host = hostport[..idx].to_ascii_lowercase();
            let port_str = &hostport[idx + 1..];
            if port_str.is_empty() {
                return Ok((host, None));
            }
            let port = port_str.parse::<u16>().map_err(|_| {
                Mv3Error::InvalidUrl(format!("invalid port '{port_str}' in '{hostport}'"))
            })?;
            Ok((host, Some(port)))
        }
        None => Ok((hostport.to_ascii_lowercase(), None)),
    }
}

/// Checks whether `host` equals `domain` or is a subdomain of `domain`
/// (case-insensitive, stripping trailing dots).
pub fn host_matches_domain(host: &str, domain: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    let d = domain.trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() || d.is_empty() {
        return false;
    }
    if h == d {
        return true;
    }
    h.len() > d.len()
        && h.ends_with(&d)
        && h.as_bytes()[h.len() - d.len() - 1] == b'.'
}

/// Computes an eTLD+1 registrable domain approximation (handles common two-part
/// public suffixes like `.co.uk`, `.com.au`, `.co.jp`, `.org.uk`, `.gov.uk`).
pub fn registrable_domain(host: &str) -> String {
    let clean = host.trim_end_matches('.').to_ascii_lowercase();
    if clean.is_empty() || clean.starts_with('[') || clean.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return clean;
    }
    let labels: Vec<&str> = clean.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() <= 2 {
        return labels.join(".");
    }
    let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    let is_two_part_tld = matches!(
        last_two.as_str(),
        "co.uk"
            | "org.uk"
            | "gov.uk"
            | "ac.uk"
            | "com.au"
            | "net.au"
            | "org.au"
            | "co.jp"
            | "or.jp"
            | "ne.jp"
            | "co.in"
            | "org.in"
            | "com.br"
            | "com.cn"
            | "co.nz"
            | "co.kr"
            | "com.sg"
    );
    if is_two_part_tld && labels.len() >= 3 {
        format!("{}.{last_two}", labels[labels.len() - 3])
    } else {
        last_two
    }
}

// ============================================================================
// Section 5: Chrome Match Patterns & Glob Matcher
// ============================================================================

/// Scheme specifier in a Chrome Match Pattern.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MatchScheme {
    /// `*` — matches `http` and `https` ONLY (per Chrome MV3 spec).
    HttpOrHttps,
    Http,
    Https,
    File,
    Ftp,
    Urn,
    Ws,
    Wss,
    ChromeExtension,
}

impl MatchScheme {
    fn parse(s: &str) -> Mv3Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "*" => Ok(Self::HttpOrHttps),
            "http" => Ok(Self::Http),
            "https" => Ok(Self::Https),
            "file" => Ok(Self::File),
            "ftp" => Ok(Self::Ftp),
            "urn" => Ok(Self::Urn),
            "ws" => Ok(Self::Ws),
            "wss" => Ok(Self::Wss),
            "chrome-extension" => Ok(Self::ChromeExtension),
            other => Err(Mv3Error::InvalidMatchPattern(format!(
                "unsupported scheme '{other}'"
            ))),
        }
    }

    fn matches(&self, scheme: &str) -> bool {
        match self {
            Self::HttpOrHttps => matches!(scheme, "http" | "https"),
            Self::Http => scheme == "http",
            Self::Https => scheme == "https",
            Self::File => scheme == "file",
            Self::Ftp => scheme == "ftp",
            Self::Urn => scheme == "urn",
            Self::Ws => scheme == "ws",
            Self::Wss => scheme == "wss",
            Self::ChromeExtension => scheme == "chrome-extension",
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::HttpOrHttps => "*",
            Self::Http => "http",
            Self::Https => "https",
            Self::File => "file",
            Self::Ftp => "ftp",
            Self::Urn => "urn",
            Self::Ws => "ws",
            Self::Wss => "wss",
            Self::ChromeExtension => "chrome-extension",
        }
    }
}

/// Host specifier in a Chrome Match Pattern.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HostPattern {
    /// `*` — matches any host.
    Any,
    /// `*.example.com` — matches `example.com` and any subdomain `a.b.example.com`.
    SubdomainAndApex(String),
    /// Exact host match (case-insensitive).
    Exact(String),
    /// Empty host (valid only for `file:///` and `urn:`).
    Empty,
}

impl HostPattern {
    fn matches(&self, host: &str) -> bool {
        match self {
            Self::Any => !host.is_empty(),
            Self::SubdomainAndApex(base) => host_matches_domain(host, base),
            Self::Exact(exact) => host.eq_ignore_ascii_case(exact),
            Self::Empty => host.is_empty(),
        }
    }
}

/// Port specifier in a Chrome Match Pattern.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PortPattern {
    Any,
    Exact(u16),
}

/// Compiled Chrome Match Pattern (`<all_urls>` or `<scheme>://<host>/<path>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MatchPattern {
    raw: String,
    all_urls: bool,
    scheme: MatchScheme,
    host: HostPattern,
    port: PortPattern,
    path_pattern: String,
}

impl MatchPattern {
    /// Parses a Chrome Match Pattern string (`<all_urls>`, `*://*.example.com/*`,
    /// `https://host:8443/api/*`, `file:///path/*`, etc.).
    pub fn parse(pattern: &str) -> Mv3Result<Self> {
        let trimmed = pattern.trim();
        if trimmed == "<all_urls>" {
            return Ok(Self {
                raw: "<all_urls>".to_string(),
                all_urls: true,
                scheme: MatchScheme::HttpOrHttps,
                host: HostPattern::Any,
                port: PortPattern::Any,
                path_pattern: "/*".to_string(),
            });
        }

        let sep = trimmed.find("://").ok_or_else(|| {
            Mv3Error::InvalidMatchPattern(format!("missing '://' in pattern '{trimmed}'"))
        })?;
        let scheme = MatchScheme::parse(&trimmed[..sep])?;
        let rest = &trimmed[sep + 3..];

        let slash = rest.find('/').ok_or_else(|| {
            Mv3Error::InvalidMatchPattern(format!(
                "missing path '/' in pattern '{trimmed}'"
            ))
        })?;
        let host_part = &rest[..slash];
        let path_part = &rest[slash..];

        let (host, port) = if host_part.is_empty() {
            if matches!(scheme, MatchScheme::File | MatchScheme::Urn) {
                (HostPattern::Empty, PortPattern::Any)
            } else {
                return Err(Mv3Error::InvalidMatchPattern(format!(
                    "empty host not allowed for scheme '{}' in '{trimmed}'",
                    scheme.as_str()
                )));
            }
        } else {
            let (raw_host, port_pat) = split_match_pattern_host_port(host_part, trimmed)?;
            let parsed_host = if raw_host == "*" {
                HostPattern::Any
            } else if let Some(sub) = raw_host.strip_prefix("*.") {
                if sub.is_empty() || sub.contains('*') || sub.starts_with('.') {
                    return Err(Mv3Error::InvalidMatchPattern(format!(
                        "invalid wildcard host '{raw_host}' in '{trimmed}'"
                    )));
                }
                HostPattern::SubdomainAndApex(sub.to_ascii_lowercase())
            } else if raw_host.contains('*') {
                return Err(Mv3Error::InvalidMatchPattern(format!(
                    "wildcard '*' in host may only be '*' or '*.domain', got '{raw_host}'"
                )));
            } else {
                HostPattern::Exact(raw_host.to_ascii_lowercase())
            };
            (parsed_host, port_pat)
        };

        Ok(Self {
            raw: trimmed.to_string(),
            all_urls: false,
            scheme,
            host,
            port,
            path_pattern: path_part.to_string(),
        })
    }

    /// Returns the original pattern string.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Returns true if this pattern is `<all_urls>`.
    pub fn is_all_urls(&self) -> bool {
        self.all_urls
    }

    /// Matches against a pre-parsed URL.
    pub fn matches_url(&self, url: &ParsedExtensionUrl) -> bool {
        if self.all_urls {
            return matches!(
                url.scheme.as_str(),
                "http" | "https" | "file" | "ftp" | "urn" | "ws" | "wss"
            );
        }
        if !self.scheme.matches(&url.scheme) {
            return false;
        }
        if !self.host.matches(&url.host) {
            return false;
        }
        match self.port {
            PortPattern::Any => {}
            PortPattern::Exact(expected) => {
                if url.effective_port() != Some(expected) {
                    return false;
                }
            }
        }
        let target_path = url.path_and_query();
        wildcard_match(&self.path_pattern, &target_path, false)
    }

    /// Convenience wrapper that parses `url_str` and matches against it.
    pub fn matches_str(&self, url_str: &str) -> bool {
        ParsedExtensionUrl::parse(url_str)
            .map(|u| self.matches_url(&u))
            .unwrap_or(false)
    }

    /// Returns true if this pattern matches every URL that `other` matches
    /// (conservative subsumption check for permission auditing).
    pub fn subsumes(&self, other: &Self) -> bool {
        if self.all_urls {
            return true;
        }
        if other.all_urls {
            return false;
        }
        let scheme_ok = self.scheme == other.scheme
            || (self.scheme == MatchScheme::HttpOrHttps
                && matches!(other.scheme, MatchScheme::Http | MatchScheme::Https));
        if !scheme_ok {
            return false;
        }
        let host_ok = match (&self.host, &other.host) {
            (HostPattern::Any, _) => true,
            (HostPattern::SubdomainAndApex(a), HostPattern::SubdomainAndApex(b)) => {
                host_matches_domain(b, a)
            }
            (HostPattern::SubdomainAndApex(a), HostPattern::Exact(b)) => {
                host_matches_domain(b, a)
            }
            (HostPattern::Exact(a), HostPattern::Exact(b)) => a == b,
            (HostPattern::Empty, HostPattern::Empty) => true,
            _ => false,
        };
        if !host_ok {
            return false;
        }
        let port_ok = match (&self.port, &other.port) {
            (PortPattern::Any, _) => true,
            (PortPattern::Exact(a), PortPattern::Exact(b)) => a == b,
            _ => false,
        };
        if !port_ok {
            return false;
        }
        self.path_pattern == "/*" || self.path_pattern == other.path_pattern
    }
}

impl fmt::Display for MatchPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

fn split_match_pattern_host_port<'a>(
    host_part: &'a str,
    full_pattern: &str,
) -> Mv3Result<(&'a str, PortPattern)> {
    if let Some(rest) = host_part.strip_prefix('[') {
        let close = rest.find(']').ok_or_else(|| {
            Mv3Error::InvalidMatchPattern(format!("unclosed IPv6 host in '{full_pattern}'"))
        })?;
        let host = &host_part[..close + 2];
        let after = &rest[close + 1..];
        if after.is_empty() {
            return Ok((host, PortPattern::Any));
        }
        let port_str = after.strip_prefix(':').ok_or_else(|| {
            Mv3Error::InvalidMatchPattern(format!("invalid port suffix in '{full_pattern}'"))
        })?;
        return parse_port_pattern(port_str, full_pattern).map(|p| (host, p));
    }
    match host_part.rfind(':') {
        Some(idx) => {
            let host = &host_part[..idx];
            let port_str = &host_part[idx + 1..];
            let port = parse_port_pattern(port_str, full_pattern)?;
            Ok((host, port))
        }
        None => Ok((host_part, PortPattern::Any)),
    }
}

fn parse_port_pattern(port_str: &str, full_pattern: &str) -> Mv3Result<PortPattern> {
    if port_str == "*" {
        return Ok(PortPattern::Any);
    }
    let p = port_str.parse::<u16>().map_err(|_| {
        Mv3Error::InvalidMatchPattern(format!(
            "invalid port '{port_str}' in pattern '{full_pattern}'"
        ))
    })?;
    Ok(PortPattern::Exact(p))
}

/// Linear-time wildcard matcher (`*` matches 0+ chars; optional `?` matches 1 char
/// when `support_question_mark` is true for Chrome content-script globs).
pub fn wildcard_match(pattern: &str, text: &str, support_question_mark: bool) -> bool {
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len()
            && (p[pi] == t[ti] || (support_question_mark && p[pi] == b'?'))
        {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

// ============================================================================
// Section 6: Permissions & Host Permission Set
// ============================================================================

/// Chrome Manifest V3 API permissions.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Permission {
    Storage,
    UnlimitedStorage,
    DeclarativeNetRequest,
    DeclarativeNetRequestWithHostAccess,
    DeclarativeNetRequestFeedback,
    Scripting,
    ActiveTab,
    Tabs,
    WebNavigation,
    Alarms,
    ContextMenus,
    Cookies,
    Notifications,
    Offscreen,
    SidePanel,
    Bookmarks,
    History,
    Downloads,
    ClipboardRead,
    ClipboardWrite,
    Identity,
    Idle,
    Power,
    BrowsingData,
    Custom(String),
}

impl Permission {
    /// Parses a Chrome permission string, rejecting deprecated MV2-only permissions.
    pub fn parse(raw: &str) -> Mv3Result<Self> {
        match raw.trim() {
            // Deprecated / forbidden in Manifest V3
            "webRequestBlocking" => Err(Mv3Error::InvalidManifest(
                "'webRequestBlocking' is not allowed in Manifest V3; use 'declarativeNetRequest'"
                    .to_string(),
            )),
            "storage" => Ok(Self::Storage),
            "unlimitedStorage" => Ok(Self::UnlimitedStorage),
            "declarativeNetRequest" => Ok(Self::DeclarativeNetRequest),
            "declarativeNetRequestWithHostAccess" => Ok(Self::DeclarativeNetRequestWithHostAccess),
            "declarativeNetRequestFeedback" => Ok(Self::DeclarativeNetRequestFeedback),
            "scripting" => Ok(Self::Scripting),
            "activeTab" => Ok(Self::ActiveTab),
            "tabs" => Ok(Self::Tabs),
            "webNavigation" => Ok(Self::WebNavigation),
            "alarms" => Ok(Self::Alarms),
            "contextMenus" => Ok(Self::ContextMenus),
            "cookies" => Ok(Self::Cookies),
            "notifications" => Ok(Self::Notifications),
            "offscreen" => Ok(Self::Offscreen),
            "sidePanel" => Ok(Self::SidePanel),
            "bookmarks" => Ok(Self::Bookmarks),
            "history" => Ok(Self::History),
            "downloads" => Ok(Self::Downloads),
            "clipboardRead" => Ok(Self::ClipboardRead),
            "clipboardWrite" => Ok(Self::ClipboardWrite),
            "identity" => Ok(Self::Identity),
            "idle" => Ok(Self::Idle),
            "power" => Ok(Self::Power),
            "browsingData" => Ok(Self::BrowsingData),
            "" => Err(Mv3Error::InvalidManifest("empty permission string".to_string())),
            other => {
                if other.contains("://") || other == "<all_urls>" {
                    return Err(Mv3Error::InvalidManifest(format!(
                        "host match pattern '{other}' must be declared in 'host_permissions', not 'permissions', in Manifest V3"
                    )));
                }
                Ok(Self::Custom(other.to_string()))
            }
        }
    }

    /// Returns the canonical Chrome manifest string for this permission.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Storage => "storage",
            Self::UnlimitedStorage => "unlimitedStorage",
            Self::DeclarativeNetRequest => "declarativeNetRequest",
            Self::DeclarativeNetRequestWithHostAccess => "declarativeNetRequestWithHostAccess",
            Self::DeclarativeNetRequestFeedback => "declarativeNetRequestFeedback",
            Self::Scripting => "scripting",
            Self::ActiveTab => "activeTab",
            Self::Tabs => "tabs",
            Self::WebNavigation => "webNavigation",
            Self::Alarms => "alarms",
            Self::ContextMenus => "contextMenus",
            Self::Cookies => "cookies",
            Self::Notifications => "notifications",
            Self::Offscreen => "offscreen",
            Self::SidePanel => "sidePanel",
            Self::Bookmarks => "bookmarks",
            Self::History => "history",
            Self::Downloads => "downloads",
            Self::ClipboardRead => "clipboardRead",
            Self::ClipboardWrite => "clipboardWrite",
            Self::Identity => "identity",
            Self::Idle => "idle",
            Self::Power => "power",
            Self::BrowsingData => "browsingData",
            Self::Custom(s) => s.as_str(),
        }
    }

    /// Returns whether this permission is eligible to be requested at runtime as an
    /// `optional_permissions` entry.
    pub fn is_optional_eligible(&self) -> bool {
        !matches!(self, Self::DeclarativeNetRequest)
    }

    /// Returns a human-readable privilege warning tier (0 = silent, 1 = medium, 2 = high).
    pub fn risk_level(&self) -> u8 {
        match self {
            Self::Storage | Self::Alarms | Self::Idle | Self::Power | Self::ActiveTab => 0,
            Self::UnlimitedStorage
            | Self::ContextMenus
            | Self::Notifications
            | Self::SidePanel
            | Self::Offscreen
            | Self::DeclarativeNetRequestWithHostAccess => 1,
            Self::DeclarativeNetRequest
            | Self::DeclarativeNetRequestFeedback
            | Self::Scripting
            | Self::Tabs
            | Self::WebNavigation
            | Self::Cookies
            | Self::Bookmarks
            | Self::History
            | Self::Downloads
            | Self::ClipboardRead
            | Self::ClipboardWrite
            | Self::Identity
            | Self::BrowsingData
            | Self::Custom(_) => 2,
        }
    }
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Manages an extension's granted, optional, withheld, and temporary `activeTab`
/// host permissions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostPermissionSet {
    /// Host patterns currently granted to the extension.
    granted: BTreeSet<MatchPattern>,
    /// Host patterns declared in `optional_host_permissions` (grantable at runtime).
    optional_declared: BTreeSet<MatchPattern>,
    /// Host patterns explicitly withheld by the user (override `granted`).
    withheld: BTreeSet<MatchPattern>,
    /// Temporary `activeTab` origin grants keyed by `tab_id -> origin`.
    active_tab_grants: BTreeMap<u64, String>,
}

impl HostPermissionSet {
    /// Creates a new `HostPermissionSet` from manifest `host_permissions` and
    /// `optional_host_permissions`.
    pub fn new(
        granted: impl IntoIterator<Item = MatchPattern>,
        optional_declared: impl IntoIterator<Item = MatchPattern>,
    ) -> Self {
        Self {
            granted: granted.into_iter().collect(),
            optional_declared: optional_declared.into_iter().collect(),
            withheld: BTreeSet::new(),
            active_tab_grants: BTreeMap::new(),
        }
    }

    /// Returns all currently granted host patterns.
    pub fn granted_patterns(&self) -> &BTreeSet<MatchPattern> {
        &self.granted
    }

    /// Returns all declared optional host patterns.
    pub fn optional_patterns(&self) -> &BTreeSet<MatchPattern> {
        &self.optional_declared
    }

    /// Returns all user-withheld host patterns.
    pub fn withheld_patterns(&self) -> &BTreeSet<MatchPattern> {
        &self.withheld
    }

    /// Grants an optional host pattern if it is subsumed by a declared optional pattern
    /// (or already granted).
    pub fn grant_optional(&mut self, pattern: MatchPattern) -> Mv3Result<bool> {
        let allowed = self.optional_declared.iter().any(|opt| opt.subsumes(&pattern))
            || self.granted.iter().any(|g| g.subsumes(&pattern));
        if !allowed {
            return Err(Mv3Error::PermissionDenied(format!(
                "host pattern '{}' was not declared in optional_host_permissions",
                pattern.as_str()
            )));
        }
        self.withheld.remove(&pattern);
        Ok(self.granted.insert(pattern))
    }

    /// Revokes a previously granted optional host pattern.
    pub fn revoke_optional(&mut self, pattern: &MatchPattern) -> bool {
        self.granted.remove(pattern)
    }

    /// Withholds access to a host pattern (user-level site access restriction).
    pub fn withhold(&mut self, pattern: MatchPattern) {
        self.withheld.insert(pattern);
    }

    /// Restores a previously withheld host pattern.
    pub fn unwithhold(&mut self, pattern: &MatchPattern) -> bool {
        self.withheld.remove(pattern)
    }

    /// Grants temporary `activeTab` access for `tab_id` scoped to `origin`.
    pub fn grant_active_tab(&mut self, tab_id: u64, origin: String) {
        self.active_tab_grants.insert(tab_id, origin);
    }

    /// Revokes any `activeTab` grant for `tab_id` (called on tab close or cross-origin navigation).
    pub fn revoke_active_tab(&mut self, tab_id: u64) -> bool {
        self.active_tab_grants.remove(&tab_id).is_some()
    }

    /// Checks whether the extension currently has host access to `url` (optionally
    /// considering a temporary `activeTab` grant on `tab_id`).
    pub fn matches_url(&self, url: &ParsedExtensionUrl, tab_id: Option<u64>) -> bool {
        // Explicit user withhold always takes precedence over static/optional grants.
        if self.withheld.iter().any(|w| w.matches_url(url)) {
            return false;
        }
        if self.granted.iter().any(|g| g.matches_url(url)) {
            return true;
        }
        if let Some(tid) = tab_id
            && let Some(granted_origin) = self.active_tab_grants.get(&tid)
                && granted_origin == &url.origin() {
                    return true;
                }
        false
    }

    /// Convenience wrapper that parses `url_str` before checking host access.
    pub fn matches_str(&self, url_str: &str, tab_id: Option<u64>) -> bool {
        ParsedExtensionUrl::parse(url_str)
            .map(|u| self.matches_url(&u, tab_id))
            .unwrap_or(false)
    }
}

// ============================================================================
// Section 7: Manifest V3 Content Security Policy (CSP) Parser & Enforcer
// ============================================================================

/// Default MV3 `extension_pages` CSP when omitted from `manifest.json`.
pub const DEFAULT_MV3_EXTENSION_PAGES_CSP: &str = "script-src 'self'; object-src 'self';";

/// Default MV3 `sandbox` CSP when omitted from `manifest.json`.
pub const DEFAULT_MV3_SANDBOX_CSP: &str =
    "sandbox allow-scripts allow-forms allow-popups allow-modals; script-src 'self' 'unsafe-inline' 'unsafe-eval'; child-src 'self';";

/// Parsed single CSP directive (e.g. `script-src 'self' 'wasm-unsafe-eval'`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CspDirective {
    pub name: String,
    pub sources: Vec<String>,
}

/// Validated Manifest V3 Content Security Policy for both `extension_pages` and
/// `sandbox` contexts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mv3CspPolicy {
    pub extension_pages_raw: String,
    pub extension_pages: BTreeMap<String, Vec<String>>,
    pub sandbox_raw: Option<String>,
    pub sandbox: Option<BTreeMap<String, Vec<String>>>,
}

impl Default for Mv3CspPolicy {
    fn default() -> Self {
        Self::parse(Some(DEFAULT_MV3_EXTENSION_PAGES_CSP), None)
            .expect("default MV3 CSP must be valid")
    }
}

impl Mv3CspPolicy {
    /// Parses and strictly validates MV3 `extension_pages` and optional `sandbox` CSP strings.
    ///
    /// Enforces Chrome Manifest V3 invariants on `extension_pages`:
    /// - Forbids `'unsafe-eval'` in `script-src`, `script-src-elem`, `default-src`, and `worker-src`.
    /// - Forbids `'unsafe-inline'` in `script-src`, `script-src-elem`, and `default-src`.
    /// - Forbids remote origins (`http:`, `https:`, `ftp:`, `ws:`, `wss:`, `*`, `data:`, `blob:`
    ///   in `script-src`/`object-src`/`worker-src`) — only `'self'`, `'wasm-unsafe-eval'`,
    ///   `'none'`, and `'inline-speculation-rules'` are permitted in `script-src`.
    /// - Forbids `object-src` from allowing remote origins (only `'self'` or `'none'`).
    pub fn parse(extension_pages: Option<&str>, sandbox: Option<&str>) -> Mv3Result<Self> {
        let ep_raw = extension_pages
            .unwrap_or(DEFAULT_MV3_EXTENSION_PAGES_CSP)
            .trim()
            .to_string();
        if ep_raw.is_empty() {
            return Err(Mv3Error::InvalidCsp(
                "extension_pages CSP cannot be empty".to_string(),
            ));
        }
        let ep_directives = parse_csp_directives(&ep_raw)?;
        validate_mv3_extension_pages_csp(&ep_directives)?;

        let (sb_raw, sb_directives) = match sandbox {
            Some(raw) => {
                let trimmed = raw.trim().to_string();
                if trimmed.is_empty() {
                    return Err(Mv3Error::InvalidCsp(
                        "sandbox CSP cannot be empty when specified".to_string(),
                    ));
                }
                let parsed = parse_csp_directives(&trimmed)?;
                if !parsed.contains_key("sandbox") {
                    return Err(Mv3Error::InvalidCsp(
                        "MV3 sandbox CSP must include the 'sandbox' directive".to_string(),
                    ));
                }
                (Some(trimmed), Some(parsed))
            }
            None => (None, None),
        };

        Ok(Self {
            extension_pages_raw: ep_raw,
            extension_pages: ep_directives,
            sandbox_raw: sb_raw,
            sandbox: sb_directives,
        })
    }

    /// Returns whether `extension_pages` permits WebAssembly compilation (`'wasm-unsafe-eval'`).
    pub fn allows_wasm_unsafe_eval(&self) -> bool {
        self.effective_script_sources()
            .iter()
            .any(|s| s.eq_ignore_ascii_case("'wasm-unsafe-eval'"))
    }

    /// Returns the effective `script-src` source list (falling back to `default-src` or `['self']`).
    pub fn effective_script_sources(&self) -> Vec<String> {
        if let Some(srcs) = self.extension_pages.get("script-src") {
            return srcs.clone();
        }
        if let Some(srcs) = self.extension_pages.get("default-src") {
            return srcs.clone();
        }
        vec!["'self'".to_string()]
    }

    /// Checks whether a script URL is permitted to execute in an extension page of `ext_id`.
    pub fn allows_extension_page_script(&self, ext_id: &ExtensionId, script_url: &str) -> bool {
        let Ok(parsed) = ParsedExtensionUrl::parse(script_url) else {
            return false;
        };
        let sources = self.effective_script_sources();
        if sources.iter().any(|s| s.eq_ignore_ascii_case("'none'")) {
            return false;
        }
        if sources.iter().any(|s| s.eq_ignore_ascii_case("'self'")) {
            return parsed.scheme == "chrome-extension"
                && parsed.host.eq_ignore_ascii_case(ext_id.as_str());
        }
        false
    }

    /// Checks whether an `connect-src` fetch/XHR/WebSocket URL is permitted by `extension_pages`.
    pub fn allows_connect_url(&self, ext_id: &ExtensionId, target_url: &str) -> bool {
        let Ok(parsed) = ParsedExtensionUrl::parse(target_url) else {
            return false;
        };
        let Some(sources) = self
            .extension_pages
            .get("connect-src")
            .or_else(|| self.extension_pages.get("default-src"))
        else {
            // Unconstrained connect-src allows network connections (subject to host_permissions)
            return true;
        };
        for src in sources {
            let lower = src.to_ascii_lowercase();
            if lower == "'none'" {
                return false;
            }
            if lower == "*" {
                return matches!(parsed.scheme.as_str(), "http" | "https" | "ws" | "wss");
            }
            if lower == "'self'" {
                if parsed.scheme == "chrome-extension"
                    && parsed.host.eq_ignore_ascii_case(ext_id.as_str())
                {
                    return true;
                }
                continue;
            }
            if let Some(scheme_only) = lower.strip_suffix(':') {
                if parsed.scheme == scheme_only {
                    return true;
                }
                continue;
            }
            if let Ok(src_url) = ParsedExtensionUrl::parse(&lower)
                && src_url.scheme == parsed.scheme && src_url.host == parsed.host {
                    return true;
                }
        }
        false
    }
}

fn parse_csp_directives(raw: &str) -> Mv3Result<BTreeMap<String, Vec<String>>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for segment in raw.split(';') {
        let trimmed = segment.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut tokens = trimmed.split_whitespace();
        let name = tokens
            .next()
            .ok_or_else(|| Mv3Error::InvalidCsp("empty CSP directive".to_string()))?
            .to_ascii_lowercase();
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(Mv3Error::InvalidCsp(format!(
                "invalid CSP directive name '{name}'"
            )));
        }
        let sources: Vec<String> = tokens.map(ToString::to_string).collect();
        // Per CSP spec, first occurrence of a directive wins.
        map.entry(name).or_insert(sources);
    }
    if map.is_empty() {
        return Err(Mv3Error::InvalidCsp(
            "CSP contained no valid directives".to_string(),
        ));
    }
    Ok(map)
}

fn validate_mv3_extension_pages_csp(directives: &BTreeMap<String, Vec<String>>) -> Mv3Result<()> {
    // Check script-controlling directives strictly
    for directive_name in ["script-src", "script-src-elem", "worker-src"] {
        if let Some(sources) = directives.get(directive_name) {
            if sources.is_empty() {
                return Err(Mv3Error::InvalidCsp(format!(
                    "directive '{directive_name}' must specify at least one source"
                )));
            }
            for src in sources {
                let lower = src.to_ascii_lowercase();
                if lower == "'unsafe-eval'" {
                    return Err(Mv3Error::InvalidCsp(format!(
                        "'unsafe-eval' is strictly forbidden in MV3 {directive_name}"
                    )));
                }
                if lower == "'unsafe-inline'" {
                    return Err(Mv3Error::InvalidCsp(format!(
                        "'unsafe-inline' is strictly forbidden in MV3 {directive_name}"
                    )));
                }
                let allowed_token = matches!(
                    lower.as_str(),
                    "'self'" | "'none'" | "'wasm-unsafe-eval'" | "'inline-speculation-rules'"
                );
                if !allowed_token {
                    return Err(Mv3Error::InvalidCsp(format!(
                        "remote or non-local script source '{src}' is forbidden in MV3 {directive_name}"
                    )));
                }
            }
        }
    }

    // Check object-src strictly: only 'self' or 'none'
    if let Some(sources) = directives.get("object-src") {
        for src in sources {
            let lower = src.to_ascii_lowercase();
            if !matches!(lower.as_str(), "'self'" | "'none'") {
                return Err(Mv3Error::InvalidCsp(format!(
                    "source '{src}' is forbidden in MV3 object-src (only 'self' or 'none' allowed)"
                )));
            }
        }
    }

    // Check default-src if script-src is absent: must also forbid unsafe-eval / remote scripts
    if let Some(sources) = directives.get("default-src") {
        let has_explicit_script_src = directives.contains_key("script-src");
        for src in sources {
            let lower = src.to_ascii_lowercase();
            if lower == "'unsafe-eval'" {
                return Err(Mv3Error::InvalidCsp(
                    "'unsafe-eval' is strictly forbidden in MV3 default-src".to_string(),
                ));
            }
            if !has_explicit_script_src
                && !matches!(
                    lower.as_str(),
                    "'self'" | "'none'" | "'wasm-unsafe-eval'"
                )
            {
                return Err(Mv3Error::InvalidCsp(format!(
                    "remote or unsafe source '{src}' in default-src without restrictive script-src is forbidden in MV3"
                )));
            }
        }
    }

    Ok(())
}

// ============================================================================
// Section 8: Manifest V3 Schema, Parser, Validator & Extension Registry
// ============================================================================

/// Execution timing for injected content scripts (`run_at`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[derive(Default)]
pub enum RunAt {
    /// Inject after any CSS files are loaded, before any DOM is constructed or scripts run.
    DocumentStart,
    /// Inject immediately after the DOM is complete, before subresources (images/frames) finish.
    DocumentEnd,
    /// Inject after `document_end` and `window.onload` have fired (default in Chrome).
    #[default]
    DocumentIdle,
}


impl RunAt {
    /// Parses Chrome's `run_at` manifest string.
    pub fn parse(s: &str) -> Mv3Result<Self> {
        match s {
            "document_start" => Ok(Self::DocumentStart),
            "document_end" => Ok(Self::DocumentEnd),
            "document_idle" => Ok(Self::DocumentIdle),
            other => Err(Mv3Error::InvalidManifest(format!(
                "invalid run_at value '{other}'"
            ))),
        }
    }

    /// Returns Chrome's canonical string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DocumentStart => "document_start",
            Self::DocumentEnd => "document_end",
            Self::DocumentIdle => "document_idle",
        }
    }
}

/// JavaScript execution world for content scripts (`world`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[derive(Default)]
pub enum ExecutionWorld {
    /// Isolated V8 world: shares DOM with page, isolated JS globals, access to content-script `chrome.*` APIs.
    #[default]
    Isolated,
    /// Page's main JS world: shares JS globals with page, ZERO access to `chrome.*` extension APIs.
    Main,
}


impl ExecutionWorld {
    /// Parses Chrome's `world` manifest string (`ISOLATED` or `MAIN`).
    pub fn parse(s: &str) -> Mv3Result<Self> {
        match s.to_ascii_uppercase().as_str() {
            "ISOLATED" => Ok(Self::Isolated),
            "MAIN" => Ok(Self::Main),
            other => Err(Mv3Error::InvalidManifest(format!(
                "invalid execution world '{other}' (expected ISOLATED or MAIN)"
            ))),
        }
    }

    /// Returns Chrome's canonical uppercase string.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Isolated => "ISOLATED",
            Self::Main => "MAIN",
        }
    }
}

/// Manifest `content_scripts[]` entry specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentScriptSpec {
    pub matches: Vec<MatchPattern>,
    pub exclude_matches: Vec<MatchPattern>,
    pub include_globs: Vec<String>,
    pub exclude_globs: Vec<String>,
    pub css: Vec<String>,
    pub js: Vec<String>,
    pub run_at: RunAt,
    pub all_frames: bool,
    pub match_about_blank: bool,
    pub match_origin_as_fallback: bool,
    pub world: ExecutionWorld,
}

impl ContentScriptSpec {
    /// Creates a minimal valid `ContentScriptSpec` with `matches` and `js` files.
    pub fn new(matches: Vec<MatchPattern>, js: Vec<String>) -> Self {
        Self {
            matches,
            exclude_matches: Vec::new(),
            include_globs: Vec::new(),
            exclude_globs: Vec::new(),
            css: Vec::new(),
            js,
            run_at: RunAt::DocumentIdle,
            all_frames: false,
            match_about_blank: false,
            match_origin_as_fallback: false,
            world: ExecutionWorld::Isolated,
        }
    }

    /// Validates that the content script spec has at least one match pattern and
    /// at least one JS or CSS resource with safe relative paths.
    pub fn validate(&self) -> Mv3Result<()> {
        if self.matches.is_empty() {
            return Err(Mv3Error::InvalidManifest(
                "content_scripts entry must have at least one match pattern".to_string(),
            ));
        }
        if self.js.is_empty() && self.css.is_empty() {
            return Err(Mv3Error::InvalidManifest(
                "content_scripts entry must specify at least one 'js' or 'css' file".to_string(),
            ));
        }
        for file in self.js.iter().chain(self.css.iter()) {
            validate_extension_relative_path(file)?;
        }
        Ok(())
    }
}

/// Validates that an extension package resource path is relative, non-empty,
/// and does not contain path traversal (`..`) or remote URL schemes.
pub fn validate_extension_relative_path(path: &str) -> Mv3Result<()> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(Mv3Error::InvalidManifest(
            "extension resource path cannot be empty".to_string(),
        ));
    }
    if trimmed.contains("://") {
        return Err(Mv3Error::InvalidManifest(format!(
            "remote resource URL '{trimmed}' is forbidden in MV3 package paths"
        )));
    }
    for segment in trimmed.split(['/', '\\']) {
        if segment == ".." {
            return Err(Mv3Error::InvalidManifest(format!(
                "path traversal '..' is forbidden in extension path '{trimmed}'"
            )));
        }
    }
    Ok(())
}

/// Manifest `background` service worker specification (MV3 only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundServiceWorkerSpec {
    pub service_worker: String,
    pub is_es_module: bool,
}

/// Manifest `declarative_net_request.rule_resources[]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnrStaticRulesetManifestEntry {
    pub id: String,
    pub enabled: bool,
    pub path: String,
}

/// Manifest `web_accessible_resources[]` entry (MV3 structured format).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebAccessibleResourceEntry {
    pub resources: Vec<String>,
    pub matches: Vec<MatchPattern>,
    pub extension_ids: Vec<String>,
    pub use_dynamic_url: bool,
}

impl WebAccessibleResourceEntry {
    /// Checks whether `resource_path` is accessible to `requester_url` (or `requester_ext_id`).
    pub fn allows(
        &self,
        resource_path: &str,
        requester_url: Option<&ParsedExtensionUrl>,
        requester_ext_id: Option<&ExtensionId>,
    ) -> bool {
        let normalized = resource_path.trim_start_matches('/');
        let path_ok = self.resources.iter().any(|pat| {
            let p = pat.trim_start_matches('/');
            wildcard_match(p, normalized, false)
        });
        if !path_ok {
            return false;
        }
        if let Some(ext) = requester_ext_id
            && self
                .extension_ids
                .iter()
                .any(|allowed| allowed == "*" || allowed == ext.as_str())
            {
                return true;
            }
        if let Some(url) = requester_url
            && self.matches.iter().any(|m| m.matches_url(url)) {
                return true;
            }
        false
    }
}

/// Manifest `externally_connectable` specification controlling which web pages
/// and other extensions may send messages or open `Port`s to this extension.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternallyConnectableSpec {
    pub ids: Vec<String>,
    pub matches: Vec<MatchPattern>,
    pub accepts_tls_channel_id: bool,
}

impl ExternallyConnectableSpec {
    /// Checks whether another extension `sender_id` is allowed to connect.
    pub fn allows_extension(&self, sender_id: &ExtensionId) -> bool {
        self.ids
            .iter()
            .any(|id| id == "*" || id == sender_id.as_str())
    }

    /// Checks whether a web page at `sender_url` is allowed to connect.
    pub fn allows_web_url(&self, sender_url: &ParsedExtensionUrl) -> bool {
        self.matches.iter().any(|m| m.matches_url(sender_url))
    }
}

/// Manifest `action` (browser toolbar button) specification.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtensionActionSpec {
    pub default_title: Option<String>,
    pub default_popup: Option<String>,
}

/// Manifest `commands` keyboard shortcut specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionCommandSpec {
    pub name: String,
    pub suggested_key: Option<String>,
    pub description: Option<String>,
}

/// Parsed Chrome extension version (`1..=4` dot-separated `u16` components).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Mv3Version {
    pub components: Vec<u16>,
    pub raw: String,
}

impl Mv3Version {
    /// Parses and validates a Chrome manifest version string (e.g. `"1.2.3.4"`).
    pub fn parse(raw: &str) -> Mv3Result<Self> {
        let trimmed = raw.trim();
        let parts: Vec<&str> = trimmed.split('.').collect();
        if parts.is_empty() || parts.len() > 4 {
            return Err(Mv3Error::InvalidManifest(format!(
                "version '{trimmed}' must have 1 to 4 dot-separated integers"
            )));
        }
        let mut components = Vec::with_capacity(parts.len());
        for part in parts {
            if part.is_empty() || (part.len() > 1 && part.starts_with('0')) {
                return Err(Mv3Error::InvalidManifest(format!(
                    "invalid version component '{part}' in '{trimmed}'"
                )));
            }
            let val = part.parse::<u16>().map_err(|_| {
                Mv3Error::InvalidManifest(format!(
                    "version component '{part}' in '{trimmed}' must be 0..=65535"
                ))
            })?;
            components.push(val);
        }
        Ok(Self {
            components,
            raw: trimmed.to_string(),
        })
    }
}

impl fmt::Display for Mv3Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

/// Parsed and strictly validated Chrome Manifest V3 document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mv3Manifest {
    pub manifest_version: u32,
    pub name: String,
    pub version: Mv3Version,
    pub description: Option<String>,
    pub key: Option<String>,
    pub permissions: BTreeSet<Permission>,
    pub optional_permissions: BTreeSet<Permission>,
    pub host_permissions: Vec<MatchPattern>,
    pub optional_host_permissions: Vec<MatchPattern>,
    pub content_scripts: Vec<ContentScriptSpec>,
    pub background: Option<BackgroundServiceWorkerSpec>,
    pub dnr_rule_resources: Vec<DnrStaticRulesetManifestEntry>,
    pub csp: Mv3CspPolicy,
    pub web_accessible_resources: Vec<WebAccessibleResourceEntry>,
    pub externally_connectable: Option<ExternallyConnectableSpec>,
    pub action: Option<ExtensionActionSpec>,
    pub commands: Vec<ExtensionCommandSpec>,
    pub minimum_chrome_version: Option<String>,
}

impl Mv3Manifest {
    /// Parses and validates a Chrome Manifest V3 JSON string.
    pub fn from_json(json_str: &str) -> Mv3Result<Self> {
        let root = Mv3Value::parse_json(json_str)?;
        Self::from_value(&root)
    }

    /// Parses and validates an `Mv3Manifest` from a parsed `Mv3Value::Object`.
    pub fn from_value(root: &Mv3Value) -> Mv3Result<Self> {
        let obj = root.as_object().ok_or_else(|| {
            Mv3Error::InvalidManifest("manifest root must be a JSON object".to_string())
        })?;

        // 1. Strict manifest_version == 3
        let mv = obj
            .get("manifest_version")
            .and_then(Mv3Value::as_u32)
            .ok_or_else(|| {
                Mv3Error::InvalidManifest("missing or non-integer 'manifest_version'".to_string())
            })?;
        if mv != 3 {
            return Err(Mv3Error::UnsupportedManifestVersion(mv));
        }

        // 2. Reject MV2-only top-level keys
        for deprecated_key in ["browser_action", "page_action"] {
            if obj.contains_key(deprecated_key) {
                return Err(Mv3Error::InvalidManifest(format!(
                    "'{deprecated_key}' is deprecated in Manifest V3; use 'action'"
                )));
            }
        }

        // 3. Name & Version
        let name = obj
            .get("name")
            .and_then(Mv3Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                Mv3Error::InvalidManifest("missing or empty 'name' string".to_string())
            })?
            .to_string();

        let version_str = obj
            .get("version")
            .and_then(Mv3Value::as_str)
            .ok_or_else(|| {
                Mv3Error::InvalidManifest("missing 'version' string".to_string())
            })?;
        let version = Mv3Version::parse(version_str)?;

        let description = obj
            .get("description")
            .and_then(Mv3Value::as_str)
            .map(ToString::to_string);
        let key = obj
            .get("key")
            .and_then(Mv3Value::as_str)
            .map(ToString::to_string);
        let minimum_chrome_version = obj
            .get("minimum_chrome_version")
            .and_then(Mv3Value::as_str)
            .map(ToString::to_string);

        // 4. Permissions & Optional Permissions
        let mut permissions = BTreeSet::new();
        if let Some(arr) = obj.get("permissions") {
            let list = arr.as_array().ok_or_else(|| {
                Mv3Error::InvalidManifest("'permissions' must be an array".to_string())
            })?;
            for item in list {
                let s = item.as_str().ok_or_else(|| {
                    Mv3Error::InvalidManifest("permission entries must be strings".to_string())
                })?;
                permissions.insert(Permission::parse(s)?);
            }
        }

        let mut optional_permissions = BTreeSet::new();
        if let Some(arr) = obj.get("optional_permissions") {
            let list = arr.as_array().ok_or_else(|| {
                Mv3Error::InvalidManifest("'optional_permissions' must be an array".to_string())
            })?;
            for item in list {
                let s = item.as_str().ok_or_else(|| {
                    Mv3Error::InvalidManifest(
                        "optional_permissions entries must be strings".to_string(),
                    )
                })?;
                let perm = Permission::parse(s)?;
                if !perm.is_optional_eligible() {
                    return Err(Mv3Error::InvalidManifest(format!(
                        "permission '{}' cannot be declared as optional",
                        perm.as_str()
                    )));
                }
                optional_permissions.insert(perm);
            }
        }

        // 5. Host Permissions & Optional Host Permissions
        let host_permissions = parse_match_pattern_array(obj.get("host_permissions"), "host_permissions")?;
        let optional_host_permissions = parse_match_pattern_array(
            obj.get("optional_host_permissions"),
            "optional_host_permissions",
        )?;

        // 6. Content Security Policy (MV3 object format only — string CSP is MV2!)
        let csp = match obj.get("content_security_policy") {
            None => Mv3CspPolicy::default(),
            Some(Mv3Value::String(_)) => {
                return Err(Mv3Error::InvalidCsp(
                    "MV3 requires 'content_security_policy' to be an object ({ extension_pages, sandbox }), not a string"
                        .to_string(),
                ));
            }
            Some(Mv3Value::Object(csp_obj)) => {
                let ep = csp_obj.get("extension_pages").and_then(Mv3Value::as_str);
                let sb = csp_obj.get("sandbox").and_then(Mv3Value::as_str);
                Mv3CspPolicy::parse(ep, sb)?
            }
            Some(_) => {
                return Err(Mv3Error::InvalidCsp(
                    "'content_security_policy' must be a JSON object".to_string(),
                ));
            }
        };

        // 7. Background Service Worker (rejects MV2 persistent pages/scripts)
        let background = match obj.get("background") {
            None => None,
            Some(val) => {
                let bg_obj = val.as_object().ok_or_else(|| {
                    Mv3Error::InvalidManifest("'background' must be an object".to_string())
                })?;
                if bg_obj.contains_key("scripts") || bg_obj.contains_key("page") {
                    return Err(Mv3Error::InvalidManifest(
                        "MV3 background must use 'service_worker', not MV2 'scripts' or 'page'"
                            .to_string(),
                    ));
                }
                if bg_obj.get("persistent").and_then(Mv3Value::as_bool) == Some(true) {
                    return Err(Mv3Error::InvalidManifest(
                        "persistent background pages are forbidden in Manifest V3".to_string(),
                    ));
                }
                let sw = bg_obj
                    .get("service_worker")
                    .and_then(Mv3Value::as_str)
                    .ok_or_else(|| {
                        Mv3Error::InvalidManifest(
                            "'background.service_worker' string is required".to_string(),
                        )
                    })?;
                validate_extension_relative_path(sw)?;
                let is_es_module = match bg_obj.get("type").and_then(Mv3Value::as_str) {
                    None | Some("classic") => false,
                    Some("module") => true,
                    Some(other) => {
                        return Err(Mv3Error::InvalidManifest(format!(
                            "invalid background.type '{other}' (expected 'classic' or 'module')"
                        )));
                    }
                };
                Some(BackgroundServiceWorkerSpec {
                    service_worker: sw.to_string(),
                    is_es_module,
                })
            }
        };

        // 8. Content Scripts
        let mut content_scripts = Vec::new();
        if let Some(cs_val) = obj.get("content_scripts") {
            let cs_arr = cs_val.as_array().ok_or_else(|| {
                Mv3Error::InvalidManifest("'content_scripts' must be an array".to_string())
            })?;
            for entry in cs_arr {
                let cs_obj = entry.as_object().ok_or_else(|| {
                    Mv3Error::InvalidManifest(
                        "each content_scripts entry must be an object".to_string(),
                    )
                })?;
                let matches = parse_match_pattern_array(cs_obj.get("matches"), "content_scripts.matches")?;
                let exclude_matches = parse_match_pattern_array(
                    cs_obj.get("exclude_matches"),
                    "content_scripts.exclude_matches",
                )?;
                let include_globs =
                    parse_string_array(cs_obj.get("include_globs"), "content_scripts.include_globs")?;
                let exclude_globs =
                    parse_string_array(cs_obj.get("exclude_globs"), "content_scripts.exclude_globs")?;
                let css = parse_string_array(cs_obj.get("css"), "content_scripts.css")?;
                let js = parse_string_array(cs_obj.get("js"), "content_scripts.js")?;
                let run_at = match cs_obj.get("run_at").and_then(Mv3Value::as_str) {
                    Some(s) => RunAt::parse(s)?,
                    None => RunAt::DocumentIdle,
                };
                let all_frames = cs_obj
                    .get("all_frames")
                    .and_then(Mv3Value::as_bool)
                    .unwrap_or(false);
                let match_about_blank = cs_obj
                    .get("match_about_blank")
                    .and_then(Mv3Value::as_bool)
                    .unwrap_or(false);
                let match_origin_as_fallback = cs_obj
                    .get("match_origin_as_fallback")
                    .and_then(Mv3Value::as_bool)
                    .unwrap_or(false);
                let world = match cs_obj.get("world").and_then(Mv3Value::as_str) {
                    Some(w) => ExecutionWorld::parse(w)?,
                    None => ExecutionWorld::Isolated,
                };
                let spec = ContentScriptSpec {
                    matches,
                    exclude_matches,
                    include_globs,
                    exclude_globs,
                    css,
                    js,
                    run_at,
                    all_frames,
                    match_about_blank,
                    match_origin_as_fallback,
                    world,
                };
                spec.validate()?;
                content_scripts.push(spec);
            }
        }

        // 9. Declarative Net Request static rule_resources
        let mut dnr_rule_resources = Vec::new();
        if let Some(dnr_val) = obj.get("declarative_net_request") {
            let dnr_obj = dnr_val.as_object().ok_or_else(|| {
                Mv3Error::InvalidManifest(
                    "'declarative_net_request' must be an object".to_string(),
                )
            })?;
            if let Some(rr_val) = dnr_obj.get("rule_resources") {
                let rr_arr = rr_val.as_array().ok_or_else(|| {
                    Mv3Error::InvalidManifest(
                        "'declarative_net_request.rule_resources' must be an array".to_string(),
                    )
                })?;
                let mut seen_ids = HashSet::new();
                for rr in rr_arr {
                    let rr_obj = rr.as_object().ok_or_else(|| {
                        Mv3Error::InvalidManifest(
                            "each rule_resources entry must be an object".to_string(),
                        )
                    })?;
                    let id = rr_obj
                        .get("id")
                        .and_then(Mv3Value::as_str)
                        .filter(|s| !s.is_empty() && !s.starts_with('_'))
                        .ok_or_else(|| {
                            Mv3Error::InvalidManifest(
                                "rule_resources.id must be a non-empty string not starting with '_'"
                                    .to_string(),
                            )
                        })?
                        .to_string();
                    if !seen_ids.insert(id.clone()) {
                        return Err(Mv3Error::InvalidManifest(format!(
                            "duplicate DNR static ruleset id '{id}'"
                        )));
                    }
                    let enabled = rr_obj
                        .get("enabled")
                        .and_then(Mv3Value::as_bool)
                        .ok_or_else(|| {
                            Mv3Error::InvalidManifest(format!(
                                "rule_resources '{id}' missing boolean 'enabled'"
                            ))
                        })?;
                    let path = rr_obj
                        .get("path")
                        .and_then(Mv3Value::as_str)
                        .ok_or_else(|| {
                            Mv3Error::InvalidManifest(format!(
                                "rule_resources '{id}' missing 'path'"
                            ))
                        })?
                        .to_string();
                    validate_extension_relative_path(&path)?;
                    dnr_rule_resources.push(DnrStaticRulesetManifestEntry { id, enabled, path });
                }
            }
        }

        // 10. Web Accessible Resources (MV3 requires array of objects)
        let mut web_accessible_resources = Vec::new();
        if let Some(war_val) = obj.get("web_accessible_resources") {
            let war_arr = war_val.as_array().ok_or_else(|| {
                Mv3Error::InvalidManifest(
                    "'web_accessible_resources' must be an array".to_string(),
                )
            })?;
            for entry in war_arr {
                let war_obj = entry.as_object().ok_or_else(|| {
                    Mv3Error::InvalidManifest(
                        "MV3 web_accessible_resources entries must be objects (not flat MV2 strings)"
                            .to_string(),
                    )
                })?;
                let resources =
                    parse_string_array(war_obj.get("resources"), "web_accessible_resources.resources")?;
                if resources.is_empty() {
                    return Err(Mv3Error::InvalidManifest(
                        "web_accessible_resources entry must list at least one resource".to_string(),
                    ));
                }
                let matches =
                    parse_match_pattern_array(war_obj.get("matches"), "web_accessible_resources.matches")?;
                let extension_ids = parse_string_array(
                    war_obj.get("extension_ids"),
                    "web_accessible_resources.extension_ids",
                )?;
                if matches.is_empty() && extension_ids.is_empty() {
                    return Err(Mv3Error::InvalidManifest(
                        "web_accessible_resources entry must specify 'matches' or 'extension_ids'"
                            .to_string(),
                    ));
                }
                let use_dynamic_url = war_obj
                    .get("use_dynamic_url")
                    .and_then(Mv3Value::as_bool)
                    .unwrap_or(false);
                web_accessible_resources.push(WebAccessibleResourceEntry {
                    resources,
                    matches,
                    extension_ids,
                    use_dynamic_url,
                });
            }
        }

        // 11. Externally Connectable
        let externally_connectable = match obj.get("externally_connectable") {
            None => None,
            Some(ec_val) => {
                let ec_obj = ec_val.as_object().ok_or_else(|| {
                    Mv3Error::InvalidManifest(
                        "'externally_connectable' must be an object".to_string(),
                    )
                })?;
                let ids = parse_string_array(ec_obj.get("ids"), "externally_connectable.ids")?;
                let matches = parse_match_pattern_array(
                    ec_obj.get("matches"),
                    "externally_connectable.matches",
                )?;
                let accepts_tls_channel_id = ec_obj
                    .get("accepts_tls_channel_id")
                    .and_then(Mv3Value::as_bool)
                    .unwrap_or(false);
                Some(ExternallyConnectableSpec {
                    ids,
                    matches,
                    accepts_tls_channel_id,
                })
            }
        };

        // 12. Action
        let action = match obj.get("action") {
            None => None,
            Some(act_val) => {
                let act_obj = act_val.as_object().ok_or_else(|| {
                    Mv3Error::InvalidManifest("'action' must be an object".to_string())
                })?;
                let default_title = act_obj
                    .get("default_title")
                    .and_then(Mv3Value::as_str)
                    .map(ToString::to_string);
                let default_popup = act_obj
                    .get("default_popup")
                    .and_then(Mv3Value::as_str)
                    .map(ToString::to_string);
                if let Some(ref p) = default_popup {
                    validate_extension_relative_path(p)?;
                }
                Some(ExtensionActionSpec {
                    default_title,
                    default_popup,
                })
            }
        };

        // 13. Commands
        let mut commands = Vec::new();
        if let Some(cmd_val) = obj.get("commands") {
            let cmd_obj = cmd_val.as_object().ok_or_else(|| {
                Mv3Error::InvalidManifest("'commands' must be an object".to_string())
            })?;
            for (cmd_name, spec_val) in cmd_obj {
                let spec_obj = spec_val.as_object().ok_or_else(|| {
                    Mv3Error::InvalidManifest(format!("command '{cmd_name}' must be an object"))
                })?;
                let suggested_key = spec_obj
                    .get("suggested_key")
                    .and_then(|v| v.as_str().or_else(|| v.get("default").and_then(Mv3Value::as_str)))
                    .map(ToString::to_string);
                let description = spec_obj
                    .get("description")
                    .and_then(Mv3Value::as_str)
                    .map(ToString::to_string);
                commands.push(ExtensionCommandSpec {
                    name: cmd_name.clone(),
                    suggested_key,
                    description,
                });
            }
        }

        let manifest = Self {
            manifest_version: mv,
            name,
            version,
            description,
            key,
            permissions,
            optional_permissions,
            host_permissions,
            optional_host_permissions,
            content_scripts,
            background,
            dnr_rule_resources,
            csp,
            web_accessible_resources,
            externally_connectable,
            action,
            commands,
            minimum_chrome_version,
        };
        manifest.validate()?;
        Ok(manifest)
    }

    /// Runs cross-field MV3 semantic validation (DNR quotas, permissions consistency, etc.).
    pub fn validate(&self) -> Mv3Result<()> {
        if self.manifest_version != 3 {
            return Err(Mv3Error::UnsupportedManifestVersion(self.manifest_version));
        }
        if self.name.trim().is_empty() {
            return Err(Mv3Error::InvalidManifest(
                "manifest name cannot be empty".to_string(),
            ));
        }
        for cs in &self.content_scripts {
            cs.validate()?;
        }
        if !self.dnr_rule_resources.is_empty() {
            let has_dnr_perm = self.permissions.contains(&Permission::DeclarativeNetRequest)
                || self
                    .permissions
                    .contains(&Permission::DeclarativeNetRequestWithHostAccess);
            if !has_dnr_perm {
                return Err(Mv3Error::InvalidManifest(
                    "'declarative_net_request' requires 'declarativeNetRequest' or 'declarativeNetRequestWithHostAccess' permission"
                        .to_string(),
                ));
            }
            if self.dnr_rule_resources.len() > MAX_NUMBER_OF_STATIC_RULESETS {
                return Err(Mv3Error::QuotaExceeded {
                    resource: "static_rulesets".to_string(),
                    limit: MAX_NUMBER_OF_STATIC_RULESETS,
                    attempted: self.dnr_rule_resources.len(),
                });
            }
            let enabled_count = self.dnr_rule_resources.iter().filter(|r| r.enabled).count();
            if enabled_count > MAX_NUMBER_OF_ENABLED_STATIC_RULESETS {
                return Err(Mv3Error::QuotaExceeded {
                    resource: "enabled_static_rulesets".to_string(),
                    limit: MAX_NUMBER_OF_ENABLED_STATIC_RULESETS,
                    attempted: enabled_count,
                });
            }
        }
        Ok(())
    }

    /// Derives the deterministic 32-char `a`–`p` `ExtensionId` from `manifest.key`
    /// if present, or from a canonical `name@version` seed otherwise.
    pub fn derive_extension_id(&self) -> ExtensionId {
        match &self.key {
            Some(k) if !k.is_empty() => ExtensionId::from_seed(k),
            _ => ExtensionId::from_seed(&format!("{}@{}", self.name, self.version)),
        }
    }
}

fn parse_string_array(val: Option<&Mv3Value>, field: &str) -> Mv3Result<Vec<String>> {
    let Some(v) = val else {
        return Ok(Vec::new());
    };
    let arr = v.as_array().ok_or_else(|| {
        Mv3Error::InvalidManifest(format!("'{field}' must be an array of strings"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| {
            Mv3Error::InvalidManifest(format!("all items in '{field}' must be strings"))
        })?;
        out.push(s.to_string());
    }
    Ok(out)
}

fn parse_match_pattern_array(val: Option<&Mv3Value>, field: &str) -> Mv3Result<Vec<MatchPattern>> {
    let raw = parse_string_array(val, field)?;
    let mut out = Vec::with_capacity(raw.len());
    for pat in raw {
        out.push(MatchPattern::parse(&pat)?);
    }
    Ok(out)
}

// ============================================================================
// Section 9: Extension Registry & Ephemeral MV3 Service Worker Lifecycle
// ============================================================================

/// Execution state of an MV3 background service worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceWorkerState {
    Stopped,
    Running,
    Terminated,
}

/// Reason why an ephemeral MV3 background service worker was woken up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceWorkerWakeReason {
    Install,
    MessageReceived,
    PortConnected(u64),
    StorageChanged(StorageAreaKind),
    DnrRuleMatched(u32),
    PermissionChanged,
    ExternalEvent(String),
}

/// Tracks Chrome MV3's ephemeral background service worker idle-timeout and
/// active-keepalive lifecycle (e.g., 30-second idle termination unless kept alive
/// by an open `MessagePort` or active event dispatch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceWorkerLifecycle {
    pub script_path: String,
    pub state: ServiceWorkerState,
    pub idle_timeout_ms: u64,
    pub last_activity_ms: u64,
    pub active_keepalives: usize,
    pub wake_count: u64,
    pub last_wake_reason: Option<ServiceWorkerWakeReason>,
}

impl ServiceWorkerLifecycle {
    /// Default Chrome MV3 service worker idle timeout (30 seconds).
    pub const DEFAULT_IDLE_TIMEOUT_MS: u64 = 30_000;

    /// Creates a new stopped service worker lifecycle tracker.
    pub fn new(script_path: impl Into<String>) -> Self {
        Self {
            script_path: script_path.into(),
            state: ServiceWorkerState::Stopped,
            idle_timeout_ms: Self::DEFAULT_IDLE_TIMEOUT_MS,
            last_activity_ms: 0,
            active_keepalives: 0,
            wake_count: 0,
            last_wake_reason: None,
        }
    }

    /// Wakes the service worker for an event at `now_ms`.
    pub fn wake(&mut self, reason: ServiceWorkerWakeReason, now_ms: u64) {
        if self.state != ServiceWorkerState::Running {
            self.state = ServiceWorkerState::Running;
            self.wake_count = self.wake_count.saturating_add(1);
        }
        self.last_activity_ms = now_ms;
        self.last_wake_reason = Some(reason);
    }

    /// Increments the active keepalive count (e.g., when a long-lived `MessagePort` opens).
    pub fn acquire_keepalive(&mut self, now_ms: u64) {
        self.active_keepalives = self.active_keepalives.saturating_add(1);
        self.last_activity_ms = now_ms;
    }

    /// Decrements the active keepalive count (e.g., when a `MessagePort` disconnects).
    pub fn release_keepalive(&mut self, now_ms: u64) {
        self.active_keepalives = self.active_keepalives.saturating_sub(1);
        self.last_activity_ms = now_ms;
    }

    /// Checks whether the worker has exceeded its idle timeout at `now_ms` and
    /// transitions it to `Stopped` if no keepalives are held. Returns `true` if stopped.
    pub fn tick_idle(&mut self, now_ms: u64) -> bool {
        if self.state == ServiceWorkerState::Running
            && self.active_keepalives == 0
            && now_ms.saturating_sub(self.last_activity_ms) >= self.idle_timeout_ms
        {
            self.state = ServiceWorkerState::Stopped;
            return true;
        }
        false
    }

    /// Forcefully terminates the service worker (e.g. on extension disable/uninstall).
    pub fn terminate(&mut self) {
        self.state = ServiceWorkerState::Terminated;
        self.active_keepalives = 0;
    }
}

/// Lifecycle state of an installed extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionState {
    Enabled,
    Disabled,
}

/// Event emitted when an extension's optional permissions are granted or revoked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionChangeEvent {
    pub extension_id: ExtensionId,
    pub added_permissions: Vec<Permission>,
    pub removed_permissions: Vec<Permission>,
    pub added_hosts: Vec<MatchPattern>,
    pub removed_hosts: Vec<MatchPattern>,
}

/// Record of an installed Manifest V3 extension in `ExtensionRegistry`.
#[derive(Debug, Clone)]
pub struct InstalledExtension {
    pub id: ExtensionId,
    pub manifest: Mv3Manifest,
    pub state: ExtensionState,
    pub install_order: u64,
    pub granted_permissions: BTreeSet<Permission>,
    pub host_permissions: HostPermissionSet,
    pub service_worker: Option<ServiceWorkerLifecycle>,
}

impl InstalledExtension {
    /// Returns true if the extension is enabled.
    pub fn is_enabled(&self) -> bool {
        self.state == ExtensionState::Enabled
    }

    /// Checks if the extension currently holds `permission`.
    pub fn has_permission(&self, permission: &Permission) -> bool {
        self.granted_permissions.contains(permission)
    }

    /// Checks if the extension currently has host access to `url` (including `activeTab`).
    pub fn can_access_url(&self, url: &ParsedExtensionUrl, tab_id: Option<u64>) -> bool {
        self.host_permissions.matches_url(url, tab_id)
    }

    /// Checks if `resource_path` is exposed via `web_accessible_resources` to the requester.
    pub fn is_web_accessible_resource(
        &self,
        resource_path: &str,
        requester_url: Option<&ParsedExtensionUrl>,
        requester_ext_id: Option<&ExtensionId>,
    ) -> bool {
        // Same-extension access is always permitted.
        if requester_ext_id == Some(&self.id) {
            return true;
        }
        self.manifest
            .web_accessible_resources
            .iter()
            .any(|entry| entry.allows(resource_path, requester_url, requester_ext_id))
    }

    /// Checks if an external web page or extension is allowed to connect/message this extension.
    pub fn allows_external_connection(
        &self,
        sender_url: Option<&ParsedExtensionUrl>,
        sender_ext_id: Option<&ExtensionId>,
    ) -> bool {
        let Some(ref ec) = self.manifest.externally_connectable else {
            return false;
        };
        if let Some(ext_id) = sender_ext_id
            && ec.allows_extension(ext_id) {
                return true;
            }
        if let Some(url) = sender_url
            && ec.allows_web_url(url) {
                return true;
            }
        false
    }
}

/// Central registry managing installed MV3 extensions, their permissions,
/// enabled/disabled state, and ephemeral background service workers.
#[derive(Debug, Default)]
pub struct ExtensionRegistry {
    extensions: BTreeMap<ExtensionId, InstalledExtension>,
    next_install_order: u64,
    permission_events: VecDeque<PermissionChangeEvent>,
}

impl ExtensionRegistry {
    /// Creates an empty `ExtensionRegistry`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs a validated `Mv3Manifest` with an automatically derived deterministic `ExtensionId`.
    pub fn install(&mut self, manifest: Mv3Manifest) -> Mv3Result<ExtensionId> {
        let id = manifest.derive_extension_id();
        self.install_with_id(id.clone(), manifest)?;
        Ok(id)
    }

    /// Installs a validated `Mv3Manifest` under an explicit `ExtensionId`.
    pub fn install_with_id(
        &mut self,
        id: ExtensionId,
        manifest: Mv3Manifest,
    ) -> Mv3Result<()> {
        manifest.validate()?;
        if self.extensions.contains_key(&id) {
            return Err(Mv3Error::ExtensionAlreadyInstalled(id.to_string()));
        }
        self.next_install_order = self.next_install_order.saturating_add(1);
        let granted_permissions = manifest.permissions.clone();
        let host_permissions = HostPermissionSet::new(
            manifest.host_permissions.clone(),
            manifest.optional_host_permissions.clone(),
        );
        let service_worker = manifest
            .background
            .as_ref()
            .map(|bg| ServiceWorkerLifecycle::new(bg.service_worker.clone()));

        self.extensions.insert(
            id.clone(),
            InstalledExtension {
                id,
                manifest,
                state: ExtensionState::Enabled,
                install_order: self.next_install_order,
                granted_permissions,
                host_permissions,
                service_worker,
            },
        );
        Ok(())
    }

    /// Updates an installed extension to a new manifest version, preserving
    /// previously granted optional permissions that remain declared in the new manifest.
    pub fn update(&mut self, id: &ExtensionId, new_manifest: Mv3Manifest) -> Mv3Result<()> {
        new_manifest.validate()?;
        let ext = self
            .extensions
            .get_mut(id)
            .ok_or_else(|| Mv3Error::ExtensionNotFound(id.to_string()))?;

        // Preserve optional permissions that were previously granted and remain optional
        let mut merged_perms = new_manifest.permissions.clone();
        for opt in &new_manifest.optional_permissions {
            if ext.granted_permissions.contains(opt) {
                merged_perms.insert(opt.clone());
            }
        }
        let mut new_hosts = HostPermissionSet::new(
            new_manifest.host_permissions.clone(),
            new_manifest.optional_host_permissions.clone(),
        );
        for old_granted in ext.host_permissions.granted_patterns() {
            if new_hosts
                .optional_patterns()
                .iter()
                .any(|o| o.subsumes(old_granted))
            {
                let _ = new_hosts.grant_optional(old_granted.clone());
            }
        }
        for withheld in ext.host_permissions.withheld_patterns() {
            new_hosts.withhold(withheld.clone());
        }

        ext.service_worker = new_manifest
            .background
            .as_ref()
            .map(|bg| ServiceWorkerLifecycle::new(bg.service_worker.clone()));
        ext.manifest = new_manifest;
        ext.granted_permissions = merged_perms;
        ext.host_permissions = new_hosts;
        Ok(())
    }

    /// Uninstalls an extension, returning its record.
    pub fn uninstall(&mut self, id: &ExtensionId) -> Mv3Result<InstalledExtension> {
        let mut ext = self
            .extensions
            .remove(id)
            .ok_or_else(|| Mv3Error::ExtensionNotFound(id.to_string()))?;
        if let Some(ref mut sw) = ext.service_worker {
            sw.terminate();
        }
        Ok(ext)
    }

    /// Enables a disabled extension.
    pub fn enable(&mut self, id: &ExtensionId) -> Mv3Result<()> {
        let ext = self
            .extensions
            .get_mut(id)
            .ok_or_else(|| Mv3Error::ExtensionNotFound(id.to_string()))?;
        ext.state = ExtensionState::Enabled;
        if let Some(ref mut sw) = ext.service_worker
            && sw.state == ServiceWorkerState::Terminated {
                sw.state = ServiceWorkerState::Stopped;
            }
        Ok(())
    }

    /// Disables an extension and terminates its background service worker.
    pub fn disable(&mut self, id: &ExtensionId) -> Mv3Result<()> {
        let ext = self
            .extensions
            .get_mut(id)
            .ok_or_else(|| Mv3Error::ExtensionNotFound(id.to_string()))?;
        ext.state = ExtensionState::Disabled;
        if let Some(ref mut sw) = ext.service_worker {
            sw.terminate();
        }
        Ok(())
    }

    /// Looks up an installed extension by ID.
    pub fn get(&self, id: &ExtensionId) -> Option<&InstalledExtension> {
        self.extensions.get(id)
    }

    /// Mutable lookup of an installed extension by ID.
    pub fn get_mut(&mut self, id: &ExtensionId) -> Option<&mut InstalledExtension> {
        self.extensions.get_mut(id)
    }

    /// Iterates over all installed extensions in deterministic install order.
    pub fn iter_by_install_order(&self) -> Vec<&InstalledExtension> {
        let mut list: Vec<&InstalledExtension> = self.extensions.values().collect();
        list.sort_by_key(|e| e.install_order);
        list
    }

    /// Iterates over all currently enabled extensions in deterministic install order.
    pub fn enabled_extensions(&self) -> Vec<&InstalledExtension> {
        self.iter_by_install_order()
            .into_iter()
            .filter(|e| e.is_enabled())
            .collect()
    }

    /// Total number of installed extensions.
    pub fn len(&self) -> usize {
        self.extensions.len()
    }

    /// Returns true if no extensions are installed.
    pub fn is_empty(&self) -> bool {
        self.extensions.is_empty()
    }

    /// Grants optional API permissions and/or optional host permissions to an extension.
    pub fn grant_optional_permissions(
        &mut self,
        id: &ExtensionId,
        permissions: &[Permission],
        hosts: &[MatchPattern],
    ) -> Mv3Result<PermissionChangeEvent> {
        let ext = self
            .extensions
            .get_mut(id)
            .ok_or_else(|| Mv3Error::ExtensionNotFound(id.to_string()))?;

        // Validate all requested permissions before mutating (atomic grant)
        for perm in permissions {
            if !ext.manifest.optional_permissions.contains(perm)
                && !ext.manifest.permissions.contains(perm)
            {
                return Err(Mv3Error::PermissionDenied(format!(
                    "permission '{}' is not declared in optional_permissions of '{}'",
                    perm.as_str(),
                    id
                )));
            }
        }
        for host in hosts {
            let ok = ext
                .host_permissions
                .optional_patterns()
                .iter()
                .any(|o| o.subsumes(host))
                || ext
                    .host_permissions
                    .granted_patterns()
                    .iter()
                    .any(|g| g.subsumes(host));
            if !ok {
                return Err(Mv3Error::PermissionDenied(format!(
                    "host pattern '{}' is not declared in optional_host_permissions of '{}'",
                    host.as_str(),
                    id
                )));
            }
        }

        let mut added_permissions = Vec::new();
        for perm in permissions {
            if ext.granted_permissions.insert(perm.clone()) {
                added_permissions.push(perm.clone());
            }
        }
        let mut added_hosts = Vec::new();
        for host in hosts {
            if ext.host_permissions.grant_optional(host.clone())? {
                added_hosts.push(host.clone());
            }
        }

        let event = PermissionChangeEvent {
            extension_id: id.clone(),
            added_permissions,
            removed_permissions: Vec::new(),
            added_hosts,
            removed_hosts: Vec::new(),
        };
        if !event.added_permissions.is_empty() || !event.added_hosts.is_empty() {
            self.permission_events.push_back(event.clone());
        }
        Ok(event)
    }

    /// Revokes previously granted optional API permissions and/or optional host permissions.
    /// Required manifest permissions cannot be revoked via `chrome.permissions.remove`.
    pub fn revoke_optional_permissions(
        &mut self,
        id: &ExtensionId,
        permissions: &[Permission],
        hosts: &[MatchPattern],
    ) -> Mv3Result<PermissionChangeEvent> {
        let ext = self
            .extensions
            .get_mut(id)
            .ok_or_else(|| Mv3Error::ExtensionNotFound(id.to_string()))?;

        for perm in permissions {
            if ext.manifest.permissions.contains(perm) {
                return Err(Mv3Error::PermissionDenied(format!(
                    "cannot revoke required manifest permission '{}'",
                    perm.as_str()
                )));
            }
        }
        for host in hosts {
            if ext.manifest.host_permissions.contains(host) {
                return Err(Mv3Error::PermissionDenied(format!(
                    "cannot revoke required host permission '{}'",
                    host.as_str()
                )));
            }
        }

        let mut removed_permissions = Vec::new();
        for perm in permissions {
            if ext.granted_permissions.remove(perm) {
                removed_permissions.push(perm.clone());
            }
        }
        let mut removed_hosts = Vec::new();
        for host in hosts {
            if ext.host_permissions.revoke_optional(host) {
                removed_hosts.push(host.clone());
            }
        }

        let event = PermissionChangeEvent {
            extension_id: id.clone(),
            added_permissions: Vec::new(),
            removed_permissions,
            added_hosts: Vec::new(),
            removed_hosts,
        };
        if !event.removed_permissions.is_empty() || !event.removed_hosts.is_empty() {
            self.permission_events.push_back(event.clone());
        }
        Ok(event)
    }

    /// Grants temporary `activeTab` access for `tab_id` on `origin` if the extension
    /// holds the `activeTab` permission.
    pub fn grant_active_tab(
        &mut self,
        id: &ExtensionId,
        tab_id: u64,
        origin: impl Into<String>,
    ) -> Mv3Result<()> {
        let ext = self
            .extensions
            .get_mut(id)
            .ok_or_else(|| Mv3Error::ExtensionNotFound(id.to_string()))?;
        if !ext.has_permission(&Permission::ActiveTab) {
            return Err(Mv3Error::PermissionDenied(format!(
                "extension '{id}' does not hold 'activeTab' permission"
            )));
        }
        ext.host_permissions.grant_active_tab(tab_id, origin.into());
        Ok(())
    }

    /// Revokes `activeTab` grants across all extensions for `tab_id`.
    pub fn revoke_active_tab_for_tab(&mut self, tab_id: u64) {
        for ext in self.extensions.values_mut() {
            ext.host_permissions.revoke_active_tab(tab_id);
        }
    }

    /// Wakes an extension's background service worker (if present and enabled).
    pub fn wake_service_worker(
        &mut self,
        id: &ExtensionId,
        reason: ServiceWorkerWakeReason,
        now_ms: u64,
    ) {
        if let Some(ext) = self.extensions.get_mut(id)
            && ext.is_enabled()
                && let Some(ref mut sw) = ext.service_worker {
                    sw.wake(reason, now_ms);
                }
    }

    /// Advances idle timers for all extension service workers, returning IDs of workers stopped.
    pub fn tick_service_worker_idle(&mut self, now_ms: u64) -> Vec<ExtensionId> {
        let mut stopped = Vec::new();
        for (id, ext) in &mut self.extensions {
            if let Some(ref mut sw) = ext.service_worker
                && sw.tick_idle(now_ms) {
                    stopped.push(id.clone());
                }
        }
        stopped
    }

    /// Drains all queued `PermissionChangeEvent`s.
    pub fn drain_permission_events(&mut self) -> Vec<PermissionChangeEvent> {
        self.permission_events.drain(..).collect()
    }
}

// ============================================================================
// Section 10: Linear-Time Thompson NFA Regex Engine & ABP/Chrome URL Filter
// ============================================================================

/// Maximum compiled NFA states per DNR `regexFilter` (mirrors Chrome's RE2 memory cap).
pub const MAX_DNR_REGEX_STATES: usize = 2048;

/// Maximum capture groups supported for `regexSubstitution` (`\1`..`\9`).
pub const MAX_REGEX_CAPTURES: usize = 10;

/// Character matcher for an NFA transition.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CharMatcher {
    Any,
    Literal(u8),
    LiteralAsciiFold(u8),
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
    Class { negated: bool, bitmap: [u64; 4] },
}

impl CharMatcher {
    fn matches(&self, b: u8) -> bool {
        match self {
            Self::Any => b != b'\n',
            Self::Literal(c) => b == *c,
            Self::LiteralAsciiFold(c) => b.to_ascii_lowercase() == *c,
            Self::Digit => b.is_ascii_digit(),
            Self::NonDigit => !b.is_ascii_digit(),
            Self::Word => b.is_ascii_alphanumeric() || b == b'_',
            Self::NonWord => !(b.is_ascii_alphanumeric() || b == b'_'),
            Self::Space => matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c),
            Self::NonSpace => !matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c),
            Self::Class { negated, bitmap } => {
                let idx = (b >> 6) as usize;
                let bit = 1u64 << (b & 63);
                let in_set = (bitmap[idx] & bit) != 0;
                if *negated { !in_set } else { in_set }
            }
        }
    }
}

/// Single NFA instruction in our Thompson / PikeVM linear-time engine.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NfaOp {
    Match,
    Byte(CharMatcher, usize),
    Split(usize, usize),
    Jump(usize),
    AnchorStart(usize),
    AnchorEnd(usize),
    Save(usize, usize),
}

/// Compiled linear-time RE2-compatible regex for `DnrCondition::regex_filter`.
///
/// Uses PikeVM simulation over active thread sets, guaranteeing $O(|P| \cdot |T|)$
/// worst-case time with zero catastrophic backtracking (immune to ReDoS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnrRegex {
    pattern: String,
    case_sensitive: bool,
    ops: Vec<NfaOp>,
    num_captures: usize,
}

impl DnrRegex {
    /// Compiles a regex pattern with optional case-sensitivity.
    pub fn compile(pattern: &str, case_sensitive: bool) -> Mv3Result<Self> {
        if pattern.is_empty() {
            return Err(Mv3Error::RegexError(
                "regexFilter cannot be empty".to_string(),
            ));
        }
        if pattern.len() > 1024 {
            return Err(Mv3Error::RegexError(format!(
                "regexFilter length {} exceeds 1024-byte limit",
                pattern.len()
            )));
        }
        let mut compiler = RegexCompiler::new(pattern.as_bytes(), case_sensitive);
        let ast = compiler.parse_alternation()?;
        if compiler.pos < compiler.input.len() {
            return Err(Mv3Error::RegexError(format!(
                "unexpected token at byte {} in regex '{pattern}'",
                compiler.pos
            )));
        }
        let mut ops = Vec::new();
        // Wrap full match in capture slot 0 (slots 0 and 1)
        let start_save = ops.len();
        ops.push(NfaOp::Save(0, start_save + 1));
        compiler.emit(&ast, &mut ops)?;
        let end_save = ops.len();
        ops.push(NfaOp::Save(1, end_save + 1));
        ops.push(NfaOp::Match);

        if ops.len() > MAX_DNR_REGEX_STATES {
            return Err(Mv3Error::RegexError(format!(
                "compiled regex exceeds maximum complexity ({} > {MAX_DNR_REGEX_STATES} states)",
                ops.len()
            )));
        }

        Ok(Self {
            pattern: pattern.to_string(),
            case_sensitive,
            ops,
            num_captures: compiler.next_group.min(MAX_REGEX_CAPTURES),
        })
    }

    /// Returns the original regex pattern string.
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    /// Returns true if the regex matches anywhere inside `text`.
    pub fn is_match(&self, text: &str) -> bool {
        self.captures(text).is_some()
    }

    /// Finds the leftmost match and capture group byte spans (`(start, end)`) in `text`.
    pub fn captures(&self, text: &str) -> Option<Vec<Option<(usize, usize)>>> {
        let bytes = text.as_bytes();
        let slots_len = self.num_captures * 2;

        // Try unanchored leftmost-first match by advancing start position
        for start_pos in 0..=bytes.len() {
            if let Some(slots) = self.run_pike_vm(bytes, start_pos, slots_len) {
                let mut groups = Vec::with_capacity(self.num_captures);
                for g in 0..self.num_captures {
                    match (slots[g * 2], slots[g * 2 + 1]) {
                        (Some(s), Some(e)) if s <= e => groups.push(Some((s, e))),
                        _ => groups.push(None),
                    }
                }
                return Some(groups);
            }
            // Fast-path: if the regex starts with `^`, only start_pos == 0 can match.
            if matches!(self.ops.get(1), Some(NfaOp::AnchorStart(_))) {
                break;
            }
        }
        None
    }

    /// Evaluates a Chrome DNR `regexSubstitution` template (`\0`, `\1`..`\9`, `\\`)
    /// against `text`. Returns `Some(substituted_url)` if matched.
    pub fn substitute(&self, text: &str, template: &str) -> Option<String> {
        let groups = self.captures(text)?;
        let mut out = String::with_capacity(template.len() + 32);
        let bytes = template.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                let next = bytes[i + 1];
                if next.is_ascii_digit() {
                    let idx = (next - b'0') as usize;
                    if let Some(Some((s, e))) = groups.get(idx) {
                        out.push_str(&text[*s..*e]);
                    }
                    i += 2;
                    continue;
                }
                if next == b'\\' {
                    out.push('\\');
                    i += 2;
                    continue;
                }
            }
            let ch = template[i..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
        Some(out)
    }

    fn run_pike_vm(
        &self,
        bytes: &[u8],
        start_pos: usize,
        slots_len: usize,
    ) -> Option<Vec<Option<usize>>> {
        let num_ops = self.ops.len();
        let mut current: Vec<(usize, Vec<Option<usize>>)> = Vec::new();
        let mut next: Vec<(usize, Vec<Option<usize>>)> = Vec::new();
        let mut visited = vec![0u32; num_ops];
        let mut gen_id = 1u32;

        let init_slots = vec![None; slots_len];
        self.add_thread(
            &mut current,
            0,
            init_slots,
            start_pos,
            bytes.len(),
            &mut visited,
            gen_id,
        );

        let mut best_match: Option<Vec<Option<usize>>> = None;

        for pos in start_pos..=bytes.len() {
            gen_id = gen_id.wrapping_add(1);
            if gen_id == 0 {
                visited.fill(0);
                gen_id = 1;
            }
            next.clear();

            for (pc, slots) in current.drain(..) {
                match &self.ops[pc] {
                    NfaOp::Match => {
                        best_match = Some(slots);
                        // Leftmost-first priority: stop checking lower-priority threads at this pos
                        break;
                    }
                    NfaOp::Byte(matcher, target)
                        if pos < bytes.len() && matcher.matches(bytes[pos]) => {
                            self.add_thread(
                                &mut next,
                                *target,
                                slots,
                                pos + 1,
                                bytes.len(),
                                &mut visited,
                                gen_id,
                            );
                        }
                    _ => {}
                }
            }

            if next.is_empty() {
                break;
            }
            std::mem::swap(&mut current, &mut next);
        }

        best_match
    }

    #[allow(clippy::too_many_arguments)]
    fn add_thread(
        &self,
        list: &mut Vec<(usize, Vec<Option<usize>>)>,
        pc: usize,
        mut slots: Vec<Option<usize>>,
        pos: usize,
        text_len: usize,
        visited: &mut [u32],
        gen_id: u32,
    ) {
        if visited[pc] == gen_id {
            return;
        }
        visited[pc] = gen_id;
        match &self.ops[pc] {
            NfaOp::Jump(target) => {
                self.add_thread(list, *target, slots, pos, text_len, visited, gen_id);
            }
            NfaOp::Split(a, b) => {
                self.add_thread(list, *a, slots.clone(), pos, text_len, visited, gen_id);
                self.add_thread(list, *b, slots, pos, text_len, visited, gen_id);
            }
            NfaOp::AnchorStart(target) => {
                if pos == 0 {
                    self.add_thread(list, *target, slots, pos, text_len, visited, gen_id);
                }
            }
            NfaOp::AnchorEnd(target) => {
                if pos == text_len {
                    self.add_thread(list, *target, slots, pos, text_len, visited, gen_id);
                }
            }
            NfaOp::Save(slot_idx, target) => {
                if *slot_idx < slots.len() {
                    slots[*slot_idx] = Some(pos);
                }
                self.add_thread(list, *target, slots, pos, text_len, visited, gen_id);
            }
            NfaOp::Byte(_, _) | NfaOp::Match => {
                list.push((pc, slots));
            }
        }
    }
}

#[derive(Debug, Clone)]
enum RegexAst {
    Empty,
    Matcher(CharMatcher),
    AnchorStart,
    AnchorEnd,
    Concat(Vec<RegexAst>),
    Alt(Vec<RegexAst>),
    Repeat {
        inner: Box<RegexAst>,
        min: usize,
        max: Option<usize>,
        non_greedy: bool,
    },
    Group {
        index: Option<usize>,
        inner: Box<RegexAst>,
    },
}

struct RegexCompiler<'a> {
    input: &'a [u8],
    pos: usize,
    case_sensitive: bool,
    next_group: usize,
}

impl<'a> RegexCompiler<'a> {
    fn new(input: &'a [u8], case_sensitive: bool) -> Self {
        Self {
            input,
            pos: 0,
            case_sensitive,
            next_group: 1,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.input.get(self.pos).copied()
    }

    fn parse_alternation(&mut self) -> Mv3Result<RegexAst> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some(b'|') {
            self.pos += 1;
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.remove(0))
        } else {
            Ok(RegexAst::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Mv3Result<RegexAst> {
        let mut items = Vec::new();
        while let Some(b) = self.peek() {
            if b == b'|' || b == b')' {
                break;
            }
            items.push(self.parse_quantified()?);
        }
        match items.len() {
            0 => Ok(RegexAst::Empty),
            1 => Ok(items.remove(0)),
            _ => Ok(RegexAst::Concat(items)),
        }
    }

    fn parse_quantified(&mut self) -> Mv3Result<RegexAst> {
        let mut node = self.parse_atom()?;
        while let Some(b) = self.peek() {
            let (min, max) = match b {
                b'*' => {
                    self.pos += 1;
                    (0, None)
                }
                b'+' => {
                    self.pos += 1;
                    (1, None)
                }
                b'?' => {
                    self.pos += 1;
                    (0, Some(1))
                }
                b'{' => self.parse_brace_quantifier()?,
                _ => break,
            };
            let non_greedy = if self.peek() == Some(b'?') {
                self.pos += 1;
                true
            } else {
                false
            };
            node = RegexAst::Repeat {
                inner: Box::new(node),
                min,
                max,
                non_greedy,
            };
        }
        Ok(node)
    }

    fn parse_brace_quantifier(&mut self) -> Mv3Result<(usize, Option<usize>)> {
        self.pos += 1; // '{'
        let min = self.parse_small_uint()?;
        let max = match self.peek() {
            Some(b'}') => {
                self.pos += 1;
                Some(min)
            }
            Some(b',') => {
                self.pos += 1;
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    None
                } else {
                    let m = self.parse_small_uint()?;
                    if self.peek() != Some(b'}') {
                        return Err(Mv3Error::RegexError(
                            "expected '}' in brace quantifier".to_string(),
                        ));
                    }
                    self.pos += 1;
                    if m < min {
                        return Err(Mv3Error::RegexError(format!(
                            "invalid quantifier {{{min},{m}}}"
                        )));
                    }
                    Some(m)
                }
            }
            _ => {
                return Err(Mv3Error::RegexError(
                    "invalid brace quantifier syntax".to_string(),
                ));
            }
        };
        if min > 64 || max.is_some_and(|m| m > 64) {
            return Err(Mv3Error::RegexError(
                "quantifier bound exceeds 64".to_string(),
            ));
        }
        Ok((min, max))
    }

    fn parse_small_uint(&mut self) -> Mv3Result<usize> {
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if start == self.pos {
            return Err(Mv3Error::RegexError(
                "expected integer in quantifier".to_string(),
            ));
        }
        let s = std::str::from_utf8(&self.input[start..self.pos])
            .map_err(|_| Mv3Error::RegexError("invalid UTF-8 in quantifier".to_string()))?;
        s.parse::<usize>()
            .map_err(|_| Mv3Error::RegexError("quantifier integer overflow".to_string()))
    }

    fn parse_atom(&mut self) -> Mv3Result<RegexAst> {
        let b = self.peek().ok_or_else(|| {
            Mv3Error::RegexError("unexpected end of regex pattern".to_string())
        })?;
        match b {
            b'^' => {
                self.pos += 1;
                Ok(RegexAst::AnchorStart)
            }
            b'$' => {
                self.pos += 1;
                Ok(RegexAst::AnchorEnd)
            }
            b'.' => {
                self.pos += 1;
                Ok(RegexAst::Matcher(CharMatcher::Any))
            }
            b'(' => {
                self.pos += 1;
                let group_index = if self.input[self.pos..].starts_with(b"?:") {
                    self.pos += 2;
                    None
                } else {
                    let idx = self.next_group;
                    if self.next_group < MAX_REGEX_CAPTURES {
                        self.next_group += 1;
                        Some(idx)
                    } else {
                        None
                    }
                };
                let inner = self.parse_alternation()?;
                if self.peek() != Some(b')') {
                    return Err(Mv3Error::RegexError(
                        "unclosed '(' group in regex".to_string(),
                    ));
                }
                self.pos += 1;
                Ok(RegexAst::Group {
                    index: group_index,
                    inner: Box::new(inner),
                })
            }
            b'[' => self.parse_char_class(),
            b'\\' => {
                self.pos += 1;
                let esc = self.peek().ok_or_else(|| {
                    Mv3Error::RegexError("trailing backslash in regex".to_string())
                })?;
                self.pos += 1;
                let matcher = match esc {
                    b'd' => CharMatcher::Digit,
                    b'D' => CharMatcher::NonDigit,
                    b'w' => CharMatcher::Word,
                    b'W' => CharMatcher::NonWord,
                    b's' => CharMatcher::Space,
                    b'S' => CharMatcher::NonSpace,
                    b'n' => CharMatcher::Literal(b'\n'),
                    b'r' => CharMatcher::Literal(b'\r'),
                    b't' => CharMatcher::Literal(b'\t'),
                    other => self.literal_matcher(other),
                };
                Ok(RegexAst::Matcher(matcher))
            }
            b'*' | b'+' | b'?' => Err(Mv3Error::RegexError(format!(
                "dangling quantifier '{}' at byte {}",
                b as char, self.pos
            ))),
            other => {
                self.pos += 1;
                Ok(RegexAst::Matcher(self.literal_matcher(other)))
            }
        }
    }

    fn literal_matcher(&self, b: u8) -> CharMatcher {
        if self.case_sensitive || !b.is_ascii_alphabetic() {
            CharMatcher::Literal(b)
        } else {
            CharMatcher::LiteralAsciiFold(b.to_ascii_lowercase())
        }
    }

    fn parse_char_class(&mut self) -> Mv3Result<RegexAst> {
        self.pos += 1; // '['
        let negated = if self.peek() == Some(b'^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut bitmap = [0u64; 4];
        let mut first = true;
        while let Some(b) = self.peek() {
            if b == b']' && !first {
                self.pos += 1;
                return Ok(RegexAst::Matcher(CharMatcher::Class { negated, bitmap }));
            }
            first = false;
            let ch = self.parse_class_byte(&mut bitmap)?;
            if let Some(start_b) = ch {
                if self.peek() == Some(b'-')
                    && self.input.get(self.pos + 1).copied() != Some(b']')
                {
                    self.pos += 1; // '-'
                    if let Some(end_b) = self.parse_class_byte(&mut bitmap)? {
                        if end_b < start_b {
                            return Err(Mv3Error::RegexError(
                                "inverted range in character class".to_string(),
                            ));
                        }
                        for c in start_b..=end_b {
                            set_bitmap_byte(&mut bitmap, c, self.case_sensitive);
                        }
                    }
                } else {
                    set_bitmap_byte(&mut bitmap, start_b, self.case_sensitive);
                }
            }
        }
        Err(Mv3Error::RegexError(
            "unterminated '[' character class in regex".to_string(),
        ))
    }

    fn parse_class_byte(&mut self, bitmap: &mut [u64; 4]) -> Mv3Result<Option<u8>> {
        let b = self.peek().ok_or_else(|| {
            Mv3Error::RegexError("unterminated character class".to_string())
        })?;
        self.pos += 1;
        if b != b'\\' {
            return Ok(Some(b));
        }
        let esc = self.peek().ok_or_else(|| {
            Mv3Error::RegexError("trailing backslash in character class".to_string())
        })?;
        self.pos += 1;
        match esc {
            b'd' => {
                for c in b'0'..=b'9' {
                    set_bitmap_byte(bitmap, c, true);
                }
                Ok(None)
            }
            b'w' => {
                for c in b'0'..=b'9' {
                    set_bitmap_byte(bitmap, c, true);
                }
                for c in b'a'..=b'z' {
                    set_bitmap_byte(bitmap, c, true);
                }
                for c in b'A'..=b'Z' {
                    set_bitmap_byte(bitmap, c, true);
                }
                set_bitmap_byte(bitmap, b'_', true);
                Ok(None)
            }
            b's' => {
                for c in [b' ', b'\t', b'\r', b'\n', 0x0b, 0x0c] {
                    set_bitmap_byte(bitmap, c, true);
                }
                Ok(None)
            }
            b'n' => Ok(Some(b'\n')),
            b'r' => Ok(Some(b'\r')),
            b't' => Ok(Some(b'\t')),
            other => Ok(Some(other)),
        }
    }

    fn emit(&self, ast: &RegexAst, ops: &mut Vec<NfaOp>) -> Mv3Result<()> {
        if ops.len() > MAX_DNR_REGEX_STATES {
            return Err(Mv3Error::RegexError(
                "regex state limit exceeded during compilation".to_string(),
            ));
        }
        match ast {
            RegexAst::Empty => Ok(()),
            RegexAst::Matcher(m) => {
                let next = ops.len() + 1;
                ops.push(NfaOp::Byte(m.clone(), next));
                Ok(())
            }
            RegexAst::AnchorStart => {
                let next = ops.len() + 1;
                ops.push(NfaOp::AnchorStart(next));
                Ok(())
            }
            RegexAst::AnchorEnd => {
                let next = ops.len() + 1;
                ops.push(NfaOp::AnchorEnd(next));
                Ok(())
            }
            RegexAst::Concat(items) => {
                for item in items {
                    self.emit(item, ops)?;
                }
                Ok(())
            }
            RegexAst::Group { index, inner } => {
                if let Some(g) = index {
                    let next = ops.len() + 1;
                    ops.push(NfaOp::Save(g * 2, next));
                }
                self.emit(inner, ops)?;
                if let Some(g) = index {
                    let next = ops.len() + 1;
                    ops.push(NfaOp::Save(g * 2 + 1, next));
                }
                Ok(())
            }
            RegexAst::Alt(branches) => {
                let mut end_jumps = Vec::with_capacity(branches.len());
                for (i, branch) in branches.iter().enumerate() {
                    let is_last = i + 1 == branches.len();
                    if !is_last {
                        let split_idx = ops.len();
                        ops.push(NfaOp::Split(split_idx + 1, 0));
                        self.emit(branch, ops)?;
                        let jmp_idx = ops.len();
                        ops.push(NfaOp::Jump(0));
                        end_jumps.push(jmp_idx);
                        let next_branch = ops.len();
                        ops[split_idx] = NfaOp::Split(split_idx + 1, next_branch);
                    } else {
                        self.emit(branch, ops)?;
                    }
                }
                let after = ops.len();
                for jmp_idx in end_jumps {
                    ops[jmp_idx] = NfaOp::Jump(after);
                }
                Ok(())
            }
            RegexAst::Repeat {
                inner,
                min,
                max,
                non_greedy,
            } => {
                // Emit `min` required copies
                for _ in 0..*min {
                    self.emit(inner, ops)?;
                }
                match max {
                    Some(max_count) => {
                        let optional_copies = max_count.saturating_sub(*min);
                        for _ in 0..optional_copies {
                            let split_idx = ops.len();
                            ops.push(NfaOp::Split(0, 0));
                            let body_start = ops.len();
                            self.emit(inner, ops)?;
                            let after = ops.len();
                            ops[split_idx] = if *non_greedy {
                                NfaOp::Split(after, body_start)
                            } else {
                                NfaOp::Split(body_start, after)
                            };
                        }
                    }
                    None => {
                        let split_idx = ops.len();
                        ops.push(NfaOp::Split(0, 0));
                        let body_start = ops.len();
                        self.emit(inner, ops)?;
                        ops.push(NfaOp::Jump(split_idx));
                        let after = ops.len();
                        ops[split_idx] = if *non_greedy {
                            NfaOp::Split(after, body_start)
                        } else {
                            NfaOp::Split(body_start, after)
                        };
                    }
                }
                Ok(())
            }
        }
    }
}

fn set_bitmap_byte(bitmap: &mut [u64; 4], b: u8, case_sensitive: bool) {
    let set_one = |bm: &mut [u64; 4], ch: u8| {
        bm[(ch >> 6) as usize] |= 1u64 << (ch & 63);
    };
    set_one(bitmap, b);
    if !case_sensitive && b.is_ascii_alphabetic() {
        set_one(bitmap, b.to_ascii_lowercase());
        set_one(bitmap, b.to_ascii_uppercase());
    }
}

/// Evaluates Chrome `declarativeNetRequest` `urlFilter` syntax:
/// - `||` at start: domain name anchor (matches beginning of domain or subdomain after `://` or `.`)
/// - `|` at start: exact start of URL
/// - `|` at end: exact end of URL
/// - `*`: wildcard matching 0 or more characters
/// - `^`: separator character (anything other than `[A-Za-z0-9_.\-%]`, or end-of-string)
pub fn match_dnr_url_filter(filter: &str, url: &str, case_sensitive: bool) -> bool {
    if filter.is_empty() {
        return true;
    }

    let (anchor_domain, anchor_start, mut core) = if let Some(rest) = filter.strip_prefix("||") {
        (true, false, rest)
    } else if let Some(rest) = filter.strip_prefix('|') {
        (false, true, rest)
    } else {
        (false, false, filter)
    };

    let anchor_end = if let Some(rest) = core.strip_suffix('|') {
        core = rest;
        true
    } else {
        false
    };

    let target_owned: String;
    let core_owned: String;
    let (target_bytes, pat_bytes) = if case_sensitive {
        (url.as_bytes(), core.as_bytes())
    } else {
        target_owned = url.to_ascii_lowercase();
        core_owned = core.to_ascii_lowercase();
        (target_owned.as_bytes(), core_owned.as_bytes())
    };

    if anchor_start {
        return dnr_filter_match_at(pat_bytes, target_bytes, 0, anchor_end);
    }

    if anchor_domain {
        // Find scheme `://` and test host start and every `.` subdomain boundary in authority
        let Some(scheme_sep) = find_subslice(target_bytes, b"://") else {
            return false;
        };
        let host_start = scheme_sep + 3;
        let authority_end = target_bytes[host_start..]
            .iter()
            .position(|&b| matches!(b, b'/' | b'?' | b'#'))
            .map(|p| host_start + p)
            .unwrap_or(target_bytes.len());

        // Candidate positions: start of host, and immediately after any '.' inside authority
        if dnr_filter_match_at(pat_bytes, target_bytes, host_start, anchor_end) {
            return true;
        }
        for pos in host_start..authority_end {
            if target_bytes[pos] == b'.'
                && pos + 1 < authority_end
                && dnr_filter_match_at(pat_bytes, target_bytes, pos + 1, anchor_end)
            {
                return true;
            }
        }
        return false;
    }

    // Unanchored substring match
    for start in 0..=target_bytes.len() {
        if dnr_filter_match_at(pat_bytes, target_bytes, start, anchor_end) {
            return true;
        }
    }
    false
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn is_dnr_separator(b: u8) -> bool {
    !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'%'))
}

fn dnr_filter_match_at(pat: &[u8], text: &[u8], start: usize, anchor_end: bool) -> bool {
    let mut pi = 0usize;
    let mut ti = start;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    loop {
        if pi == pat.len() {
            if !anchor_end || ti == text.len() {
                return true;
            }
            // If anchored at end but not at end of text, backtrack to last `*` if any
            if let Some(sp) = star_pi
                && star_ti < text.len() {
                    star_ti += 1;
                    ti = star_ti;
                    pi = sp + 1;
                    continue;
                }
            return false;
        }

        let pb = pat[pi];
        if pb == b'*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
            continue;
        }

        if pb == b'^' {
            if ti == text.len() {
                // `^` matches end-of-string
                pi += 1;
                continue;
            }
            if is_dnr_separator(text[ti]) {
                pi += 1;
                ti += 1;
                continue;
            }
        } else if ti < text.len() && pb == text[ti] {
            pi += 1;
            ti += 1;
            continue;
        }

        // Mismatch: backtrack to previous `*`
        if let Some(sp) = star_pi
            && star_ti < text.len() {
                star_ti += 1;
                ti = star_ti;
                pi = sp + 1;
                continue;
            }
        return false;
    }
}

// ============================================================================
// Section 11: `chrome.declarativeNetRequest` (DNR) Rule Engine
// ============================================================================

/// Chrome MV3 DNR default quota: maximum dynamic rules per extension.
pub const MAX_NUMBER_OF_DYNAMIC_RULES: usize = 30_000;
/// Chrome MV3 DNR default quota: maximum session rules per extension.
pub const MAX_NUMBER_OF_SESSION_RULES: usize = 5_000;
/// Chrome MV3 DNR default quota: maximum static rulesets declared in manifest.
pub const MAX_NUMBER_OF_STATIC_RULESETS: usize = 100;
/// Chrome MV3 DNR default quota: maximum simultaneously enabled static rulesets.
pub const MAX_NUMBER_OF_ENABLED_STATIC_RULESETS: usize = 50;
/// Chrome MV3 DNR default quota: guaranteed minimum static rules per extension.
pub const GUARANTEED_MINIMUM_STATIC_RULES: usize = 30_000;
/// Chrome MV3 DNR default quota: maximum regexFilter rules per extension.
pub const MAX_NUMBER_OF_REGEX_RULES: usize = 1_000;
/// Chrome MV3 DNR default quota: maximum unsafe dynamic rules (Redirect / ModifyHeaders).
pub const MAX_NUMBER_OF_UNSAFE_DYNAMIC_RULES: usize = 5_000;

/// Configurable Chrome MV3 DNR quota limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnrQuotaConfig {
    pub max_dynamic_rules: usize,
    pub max_session_rules: usize,
    pub max_static_rulesets: usize,
    pub max_enabled_static_rulesets: usize,
    pub max_static_rules: usize,
    pub max_regex_rules: usize,
    pub max_unsafe_dynamic_rules: usize,
}

impl Default for DnrQuotaConfig {
    fn default() -> Self {
        Self {
            max_dynamic_rules: MAX_NUMBER_OF_DYNAMIC_RULES,
            max_session_rules: MAX_NUMBER_OF_SESSION_RULES,
            max_static_rulesets: MAX_NUMBER_OF_STATIC_RULESETS,
            max_enabled_static_rulesets: MAX_NUMBER_OF_ENABLED_STATIC_RULESETS,
            max_static_rules: GUARANTEED_MINIMUM_STATIC_RULES,
            max_regex_rules: MAX_NUMBER_OF_REGEX_RULES,
            max_unsafe_dynamic_rules: MAX_NUMBER_OF_UNSAFE_DYNAMIC_RULES,
        }
    }
}

/// Ruleset lifecycle tier in `chrome.declarativeNetRequest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DnrRulesetKind {
    /// Packaged in the extension manifest (`rule_resources`), toggled via `updateEnabledRulesets`.
    Static,
    /// Persisted across browser sessions via `updateDynamicRules`.
    Dynamic,
    /// In-memory only, cleared on browser restart/reload via `updateSessionRules`.
    Session,
}

impl DnrRulesetKind {
    /// Tie-breaker precedence when priority and action type are equal (higher wins).
    fn precedence_rank(self) -> u8 {
        match self {
            Self::Static => 1,
            Self::Dynamic => 2,
            Self::Session => 3,
        }
    }
}

/// Network request resource type (`chrome.declarativeNetRequest.ResourceType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResourceType {
    MainFrame,
    SubFrame,
    Stylesheet,
    Script,
    Image,
    Font,
    Object,
    XmlHttpRequest,
    Ping,
    CspReport,
    Media,
    WebSocket,
    WebTransport,
    WebBundle,
    Other,
}

/// First-party vs third-party request classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DomainType {
    FirstParty,
    ThirdParty,
}

/// HTTP request method for DNR filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RequestMethod {
    Connect,
    Delete,
    Get,
    Head,
    Options,
    Patch,
    Post,
    Put,
    Other,
}

impl RequestMethod {
    /// Parses an HTTP method string (case-insensitive).
    pub fn parse(raw: &str) -> Self {
        match raw.to_ascii_uppercase().as_str() {
            "CONNECT" => Self::Connect,
            "DELETE" => Self::Delete,
            "GET" => Self::Get,
            "HEAD" => Self::Head,
            "OPTIONS" => Self::Options,
            "PATCH" => Self::Patch,
            "POST" => Self::Post,
            "PUT" => Self::Put,
            _ => Self::Other,
        }
    }
}

/// Operation to perform on a request or response HTTP header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeaderOperation {
    /// Replace all existing values of the header with `value` (or add if absent).
    Set,
    /// Append `value` to existing header values (comma-separated or multi-header).
    Append,
    /// Remove all occurrences of the header.
    Remove,
}

/// Specification of a single header modification in `DnrAction::ModifyHeaders`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModifyHeaderInfo {
    pub header: String,
    pub operation: HeaderOperation,
    pub value: Option<String>,
}

impl ModifyHeaderInfo {
    /// Constructs a `Set` header operation.
    pub fn set(header: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            header: header.into(),
            operation: HeaderOperation::Set,
            value: Some(value.into()),
        }
    }

    /// Constructs an `Append` header operation.
    pub fn append(header: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            header: header.into(),
            operation: HeaderOperation::Append,
            value: Some(value.into()),
        }
    }

    /// Constructs a `Remove` header operation.
    pub fn remove(header: impl Into<String>) -> Self {
        Self {
            header: header.into(),
            operation: HeaderOperation::Remove,
            value: None,
        }
    }

    fn validate(&self) -> Mv3Result<()> {
        let name = self.header.trim();
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(Mv3Error::RuleValidation(format!(
                "invalid HTTP header name '{}'",
                self.header
            )));
        }
        match self.operation {
            HeaderOperation::Set | HeaderOperation::Append => {
                let val = self.value.as_deref().ok_or_else(|| {
                    Mv3Error::RuleValidation(format!(
                        "header '{}' with {:?} requires a value",
                        self.header, self.operation
                    ))
                })?;
                if val.contains('\r') || val.contains('\n') {
                    return Err(Mv3Error::RuleValidation(format!(
                        "CRLF injection forbidden in header '{}' value",
                        self.header
                    )));
                }
            }
            HeaderOperation::Remove => {
                if self.value.is_some() {
                    return Err(Mv3Error::RuleValidation(format!(
                        "header '{}' with Remove must not specify a value",
                        self.header
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Key-value pair for `QueryTransform::add_or_replace_params`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryKeyValue {
    pub key: String,
    pub value: String,
    pub replace_only: bool,
}

/// Query string mutation specification for `UrlTransform`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryTransform {
    /// Query parameter keys to strip from the URL.
    pub remove_params: Vec<String>,
    /// Query parameter keys to add or replace.
    pub add_or_replace_params: Vec<QueryKeyValue>,
}

/// Component-wise URL transformation specification (`chrome.declarativeNetRequest.URLTransform`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UrlTransform {
    pub scheme: Option<String>,
    pub host: Option<String>,
    pub port: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub path: Option<String>,
    /// Full replacement query string (mutually exclusive with `query_transform`).
    pub query: Option<String>,
    pub query_transform: Option<QueryTransform>,
    pub fragment: Option<String>,
}

impl UrlTransform {
    /// Applies this transform to `base_url` and returns the transformed URL string.
    pub fn apply(&self, base_url: &ParsedExtensionUrl) -> Mv3Result<String> {
        let mut next = base_url.clone();

        if let Some(ref scheme) = self.scheme {
            let s = scheme.to_ascii_lowercase();
            if !matches!(s.as_str(), "http" | "https" | "ftp" | "chrome-extension") {
                return Err(Mv3Error::RuleValidation(format!(
                    "unsupported redirect scheme '{scheme}'"
                )));
            }
            next.scheme = s;
        }
        if let Some(ref host) = self.host {
            next.host = host.to_ascii_lowercase();
        }
        if let Some(ref port_str) = self.port {
            if port_str.is_empty() {
                next.port = None;
            } else {
                let p = port_str.parse::<u16>().map_err(|_| {
                    Mv3Error::RuleValidation(format!("invalid transform port '{port_str}'"))
                })?;
                next.port = Some(p);
            }
        }
        if let Some(ref user) = self.username {
            next.username = user.clone();
        }
        if let Some(ref pass) = self.password {
            next.password = pass.clone();
        }
        if let Some(ref path) = self.path {
            if path.is_empty() {
                next.path = "/".to_string();
            } else if path.starts_with('/') {
                next.path = path.clone();
            } else {
                next.path = format!("/{path}");
            }
        }
        if let Some(ref raw_query) = self.query {
            if raw_query.is_empty() {
                next.query = None;
            } else {
                next.query = Some(raw_query.trim_start_matches('?').to_string());
            }
        } else if let Some(ref qt) = self.query_transform {
            next.query = apply_query_transform(next.query.as_deref(), qt);
        }
        if let Some(ref frag) = self.fragment {
            if frag.is_empty() {
                next.fragment = None;
            } else {
                next.fragment = Some(frag.trim_start_matches('#').to_string());
            }
        }

        Ok(next.to_url_string())
    }
}

fn apply_query_transform(existing: Option<&str>, qt: &QueryTransform) -> Option<String> {
    let mut pairs: Vec<(String, Option<String>)> = Vec::new();
    if let Some(q) = existing
        && !q.is_empty() {
            for seg in q.split('&') {
                if seg.is_empty() {
                    continue;
                }
                match seg.find('=') {
                    Some(idx) => pairs.push((seg[..idx].to_string(), Some(seg[idx + 1..].to_string()))),
                    None => pairs.push((seg.to_string(), None)),
                }
            }
        }

    // Remove specified params
    if !qt.remove_params.is_empty() {
        let remove_set: HashSet<&str> = qt.remove_params.iter().map(String::as_str).collect();
        pairs.retain(|(k, _)| !remove_set.contains(k.as_str()));
    }

    // Add or replace params
    for kv in &qt.add_or_replace_params {
        let mut replaced = false;
        for (k, v) in &mut pairs {
            if k == &kv.key {
                *v = Some(kv.value.clone());
                replaced = true;
            }
        }
        if !replaced && !kv.replace_only {
            pairs.push((kv.key.clone(), Some(kv.value.clone())));
        }
    }

    if pairs.is_empty() {
        return None;
    }
    let rendered = pairs
        .into_iter()
        .map(|(k, v)| match v {
            Some(val) => format!("{k}={val}"),
            None => k,
        })
        .collect::<Vec<_>>()
        .join("&");
    Some(rendered)
}

/// Target specification for `DnrAction::Redirect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedirectSpec {
    /// Redirect to a literal absolute URL.
    Url(String),
    /// Redirect to a packaged resource inside the extension (`chrome-extension://<id>/<path>`).
    ExtensionPath(String),
    /// Redirect by transforming components of the matched URL.
    Transform(Box<UrlTransform>),
    /// Redirect by substituting capture groups from `DnrCondition::regex_filter`.
    RegexSubstitution(String),
}

/// Action taken when a `DnrRule` matches a network request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnrAction {
    /// Cancel/block the network request.
    Block,
    /// Explicitly allow the request, preventing lower-priority block/redirect/upgrade rules.
    Allow,
    /// Allow this frame request (`main_frame`/`sub_frame`) AND all descendant subresource
    /// requests in its frame hierarchy (unless overridden by a strictly higher-priority rule).
    AllowAllRequests,
    /// Redirect the request to another URL or transformed URL.
    Redirect(RedirectSpec),
    /// Upgrade `http://` or `ftp://` requests to `https://`.
    UpgradeScheme,
    /// Mutate HTTP request and/or response headers.
    ModifyHeaders {
        request_headers: Vec<ModifyHeaderInfo>,
        response_headers: Vec<ModifyHeaderInfo>,
    },
}

impl DnrAction {
    /// Chrome MV3 action tie-breaker precedence for equal-priority rules (higher wins).
    /// Order: `Allow` > `AllowAllRequests` > `Block` > `UpgradeScheme` > `Redirect`.
    fn tie_break_rank(&self) -> u8 {
        match self {
            Self::Allow => 5,
            Self::AllowAllRequests => 4,
            Self::Block => 3,
            Self::UpgradeScheme => 2,
            Self::Redirect(_) => 1,
            Self::ModifyHeaders { .. } => 0,
        }
    }

    /// Returns whether Chrome classifies this action as an "unsafe" dynamic rule
    /// (counted against `MAX_NUMBER_OF_UNSAFE_DYNAMIC_RULES` and requiring host access).
    pub fn is_unsafe_action(&self) -> bool {
        matches!(self, Self::Redirect(_) | Self::ModifyHeaders { .. })
    }

    /// Returns whether this action requires host permissions on the request URL
    /// (per Chrome MV3: `Redirect` to non-extension URLs and `ModifyHeaders` require host access).
    pub fn requires_host_permission(&self) -> bool {
        match self {
            Self::ModifyHeaders { .. } => true,
            Self::Redirect(RedirectSpec::ExtensionPath(_)) => false,
            Self::Redirect(_) => true,
            Self::Block | Self::Allow | Self::AllowAllRequests | Self::UpgradeScheme => false,
        }
    }
}

/// Header matching condition for `response_headers` / `excluded_response_headers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderCondition {
    pub header: String,
    pub values: Vec<String>,
    pub excluded_values: Vec<String>,
}

impl HeaderCondition {
    fn matches(&self, headers: &[(String, String)]) -> bool {
        let mut found_header = false;
        for (name, val) in headers {
            if !name.eq_ignore_ascii_case(&self.header) {
                continue;
            }
            found_header = true;
            if self
                .excluded_values
                .iter()
                .any(|ev| val.eq_ignore_ascii_case(ev))
            {
                return false;
            }
            if !self.values.is_empty() && !self.values.iter().any(|v| val.eq_ignore_ascii_case(v))
            {
                continue;
            }
            if self.values.is_empty() || self.values.iter().any(|v| val.eq_ignore_ascii_case(v)) {
                return true;
            }
        }
        if !found_header {
            return false;
        }
        self.values.is_empty()
    }
}

/// Matching condition for a `DnrRule`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[derive(Default)]
pub struct DnrCondition {
    pub url_filter: Option<String>,
    pub regex_filter: Option<String>,
    pub is_url_filter_case_sensitive: bool,
    pub resource_types: Vec<ResourceType>,
    pub excluded_resource_types: Vec<ResourceType>,
    pub initiator_domains: Vec<String>,
    pub excluded_initiator_domains: Vec<String>,
    pub request_domains: Vec<String>,
    pub excluded_request_domains: Vec<String>,
    pub domain_type: Option<DomainType>,
    pub request_methods: Vec<RequestMethod>,
    pub excluded_request_methods: Vec<RequestMethod>,
    pub tab_ids: Vec<i64>,
    pub excluded_tab_ids: Vec<i64>,
    pub response_headers: Vec<HeaderCondition>,
    pub excluded_response_headers: Vec<HeaderCondition>,
}


impl DnrCondition {
    /// Creates a condition matching a Chrome/ABP `urlFilter`.
    pub fn with_url_filter(filter: impl Into<String>) -> Self {
        Self {
            url_filter: Some(filter.into()),
            ..Self::default()
        }
    }

    /// Creates a condition matching a `regexFilter`.
    pub fn with_regex_filter(regex: impl Into<String>) -> Self {
        Self {
            regex_filter: Some(regex.into()),
            ..Self::default()
        }
    }
}

/// A single `chrome.declarativeNetRequest` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnrRule {
    /// Unique positive integer rule ID within its ruleset (`>= 1`).
    pub id: u32,
    /// Rule priority (`>= 1`, higher value = higher priority).
    pub priority: u32,
    /// Action to take on match.
    pub action: DnrAction,
    /// Request matching condition.
    pub condition: DnrCondition,
}

impl DnrRule {
    /// Creates a new `DnrRule` with default priority `1`.
    pub fn new(id: u32, action: DnrAction, condition: DnrCondition) -> Self {
        Self {
            id,
            priority: 1,
            action,
            condition,
        }
    }

    /// Builder helper to set rule priority.
    pub fn with_priority(mut self, priority: u32) -> Self {
        self.priority = priority;
        self
    }

    /// Validates Chrome MV3 DNR rule invariants and compiles any `regex_filter`.
    pub fn validate(&self) -> Mv3Result<Option<DnrRegex>> {
        if self.id == 0 {
            return Err(Mv3Error::RuleValidation(
                "DNR rule id must be >= 1".to_string(),
            ));
        }
        if self.priority == 0 {
            return Err(Mv3Error::RuleValidation(format!(
                "DNR rule {} priority must be >= 1",
                self.id
            )));
        }
        if self.condition.url_filter.is_some() && self.condition.regex_filter.is_some() {
            return Err(Mv3Error::RuleValidation(format!(
                "DNR rule {} cannot specify both url_filter and regex_filter",
                self.id
            )));
        }
        if !self.condition.resource_types.is_empty()
            && !self.condition.excluded_resource_types.is_empty()
        {
            return Err(Mv3Error::RuleValidation(format!(
                "DNR rule {} cannot specify both resource_types and excluded_resource_types",
                self.id
            )));
        }
        if !self.condition.request_methods.is_empty()
            && !self.condition.excluded_request_methods.is_empty()
        {
            return Err(Mv3Error::RuleValidation(format!(
                "DNR rule {} cannot specify both request_methods and excluded_request_methods",
                self.id
            )));
        }
        if !self.condition.tab_ids.is_empty() && !self.condition.excluded_tab_ids.is_empty() {
            return Err(Mv3Error::RuleValidation(format!(
                "DNR rule {} cannot specify both tab_ids and excluded_tab_ids",
                self.id
            )));
        }

        // Validate action-specific constraints
        match &self.action {
            DnrAction::AllowAllRequests => {
                // Chrome requires AllowAllRequests to specify resource_types limited to main_frame/sub_frame
                if self.condition.resource_types.is_empty()
                    || !self
                        .condition
                        .resource_types
                        .iter()
                        .all(|rt| matches!(rt, ResourceType::MainFrame | ResourceType::SubFrame))
                {
                    return Err(Mv3Error::RuleValidation(format!(
                        "DNR rule {} with AllowAllRequests must restrict resource_types to MainFrame and/or SubFrame",
                        self.id
                    )));
                }
            }
            DnrAction::Redirect(spec) => match spec {
                RedirectSpec::Url(u) => {
                    let parsed = ParsedExtensionUrl::parse(u)?;
                    if !matches!(
                        parsed.scheme.as_str(),
                        "http" | "https" | "chrome-extension" | "data"
                    ) {
                        return Err(Mv3Error::RuleValidation(format!(
                            "DNR rule {} redirect URL has unsupported scheme '{}'",
                            self.id, parsed.scheme
                        )));
                    }
                }
                RedirectSpec::ExtensionPath(p) => {
                    if !p.starts_with('/') {
                        return Err(Mv3Error::RuleValidation(format!(
                            "DNR rule {} extension_path '{}' must start with '/'",
                            self.id, p
                        )));
                    }
                    validate_extension_relative_path(p)?;
                }
                RedirectSpec::Transform(tf) => {
                    if tf.query.is_some() && tf.query_transform.is_some() {
                        return Err(Mv3Error::RuleValidation(format!(
                            "DNR rule {} UrlTransform cannot set both query and query_transform",
                            self.id
                        )));
                    }
                }
                RedirectSpec::RegexSubstitution(_) => {
                    if self.condition.regex_filter.is_none() {
                        return Err(Mv3Error::RuleValidation(format!(
                            "DNR rule {} regexSubstitution requires regex_filter",
                            self.id
                        )));
                    }
                }
            },
            DnrAction::ModifyHeaders {
                request_headers,
                response_headers,
            } => {
                if request_headers.is_empty() && response_headers.is_empty() {
                    return Err(Mv3Error::RuleValidation(format!(
                        "DNR rule {} ModifyHeaders must specify at least one request or response header",
                        self.id
                    )));
                }
                for h in request_headers.iter().chain(response_headers.iter()) {
                    h.validate()?;
                }
            }
            DnrAction::Block | DnrAction::Allow | DnrAction::UpgradeScheme => {}
        }

        let compiled_regex = match &self.condition.regex_filter {
            Some(pat) => Some(DnrRegex::compile(
                pat,
                self.condition.is_url_filter_case_sensitive,
            )?),
            None => None,
        };

        Ok(compiled_regex)
    }
}

/// Internal compiled representation of a `DnrRule` for high-speed evaluation.
#[derive(Debug, Clone)]
struct CompiledDnrRule {
    rule: DnrRule,
    compiled_regex: Option<DnrRegex>,
    /// Optional domain anchor extracted from `||domain.com` or `request_domains` for O(1) bucket indexing.
    index_domains: Vec<String>,
}

impl CompiledDnrRule {
    fn compile(rule: DnrRule) -> Mv3Result<Self> {
        let compiled_regex = rule.validate()?;
        let mut index_domains = Vec::new();

        if !rule.condition.request_domains.is_empty() {
            for d in &rule.condition.request_domains {
                let norm = d.trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
                if !norm.is_empty() {
                    index_domains.push(norm);
                }
            }
        } else if let Some(ref filter) = rule.condition.url_filter
            && let Some(domain) = extract_url_filter_domain_anchor(filter) {
                index_domains.push(domain);
            }

        Ok(Self {
            rule,
            compiled_regex,
            index_domains,
        })
    }

    fn matches(&self, ctx: &DnrRequestContext, parsed_url: &ParsedExtensionUrl) -> bool {
        let cond = &self.rule.condition;

        // 1. Resource types
        if !cond.resource_types.is_empty() && !cond.resource_types.contains(&ctx.resource_type) {
            return false;
        }
        if cond.excluded_resource_types.contains(&ctx.resource_type) {
            return false;
        }

        // 2. Request methods
        if !cond.request_methods.is_empty() && !cond.request_methods.contains(&ctx.method) {
            return false;
        }
        if cond.excluded_request_methods.contains(&ctx.method) {
            return false;
        }

        // 3. Tab IDs
        let tab_i64 = ctx.tab_id as i64;
        if !cond.tab_ids.is_empty() && !cond.tab_ids.contains(&tab_i64) {
            return false;
        }
        if cond.excluded_tab_ids.contains(&tab_i64) {
            return false;
        }

        // 4. Request domains / excluded request domains
        if !cond.request_domains.is_empty()
            && !cond
                .request_domains
                .iter()
                .any(|d| parsed_url.domain_matches(d))
        {
            return false;
        }
        if cond
            .excluded_request_domains
            .iter()
            .any(|d| parsed_url.domain_matches(d))
        {
            return false;
        }

        // 5. Initiator domains / excluded initiator domains
        if !cond.initiator_domains.is_empty() {
            let Some(ref init_host) = ctx.initiator_host else {
                return false;
            };
            if !cond
                .initiator_domains
                .iter()
                .any(|d| host_matches_domain(init_host, d))
            {
                return false;
            }
        }
        if let Some(ref init_host) = ctx.initiator_host
            && cond
                .excluded_initiator_domains
                .iter()
                .any(|d| host_matches_domain(init_host, d))
            {
                return false;
            }

        // 6. Domain type (firstParty vs thirdParty)
        if let Some(expected_dt) = cond.domain_type {
            let actual_dt = match &ctx.initiator_host {
                Some(init_host)
                    if !init_host.is_empty()
                        && registrable_domain(init_host) == parsed_url.registrable_site() =>
                {
                    DomainType::FirstParty
                }
                None => DomainType::FirstParty,
                _ => DomainType::ThirdParty,
            };
            if actual_dt != expected_dt {
                return false;
            }
        }

        // 7. Response header conditions (if evaluating at response stage)
        if !cond.response_headers.is_empty()
            && !cond
                .response_headers
                .iter()
                .all(|hc| hc.matches(&ctx.response_headers))
        {
            return false;
        }
        if cond
            .excluded_response_headers
            .iter()
            .any(|hc| hc.matches(&ctx.response_headers))
        {
            return false;
        }

        // 8. URL filter or Regex filter
        if let Some(ref filter) = cond.url_filter
            && !match_dnr_url_filter(filter, &ctx.url, cond.is_url_filter_case_sensitive) {
                return false;
            }
        if let Some(ref regex) = self.compiled_regex
            && !regex.is_match(&ctx.url) {
                return false;
            }

        true
    }
}

/// Extracts a clean lowercase domain suffix from an ABP `||example.com^` or
/// `||ads.example.com/path` filter so it can be placed into a hash-indexed domain bucket.
fn extract_url_filter_domain_anchor(filter: &str) -> Option<String> {
    let rest = filter.strip_prefix("||")?;
    let end = rest
        .find(['/', '^', '*', '?', '#', ':', '|'])
        .unwrap_or(rest.len());
    let candidate = &rest[..end];
    if candidate.is_empty()
        || !candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        || !candidate.contains('.')
    {
        return None;
    }
    Some(candidate.trim_end_matches('.').to_ascii_lowercase())
}

/// Domain-indexed ruleset storage enabling sub-millisecond evaluation of 10,000+ rules.
#[derive(Debug, Clone)]
struct DnrRuleset {
    id: String,
    kind: DnrRulesetKind,
    enabled: bool,
    rules: BTreeMap<u32, CompiledDnrRule>,
    /// Maps lowercase domain suffix -> list of rule IDs anchored to that domain.
    domain_buckets: HashMap<String, Vec<u32>>,
    /// Rule IDs that cannot be narrowed to a specific domain bucket.
    global_rules: Vec<u32>,
    regex_count: usize,
    unsafe_count: usize,
}

impl DnrRuleset {
    fn new(id: impl Into<String>, kind: DnrRulesetKind, enabled: bool) -> Self {
        Self {
            id: id.into(),
            kind,
            enabled,
            rules: BTreeMap::new(),
            domain_buckets: HashMap::new(),
            global_rules: Vec::new(),
            regex_count: 0,
            unsafe_count: 0,
        }
    }

    fn rebuild_index(&mut self) {
        self.domain_buckets.clear();
        self.global_rules.clear();
        self.regex_count = 0;
        self.unsafe_count = 0;
        for (&rule_id, compiled) in &self.rules {
            if compiled.compiled_regex.is_some() {
                self.regex_count += 1;
            }
            if compiled.rule.action.is_unsafe_action() {
                self.unsafe_count += 1;
            }
            if compiled.index_domains.is_empty() {
                self.global_rules.push(rule_id);
            } else {
                for dom in &compiled.index_domains {
                    self.domain_buckets
                        .entry(dom.clone())
                        .or_default()
                        .push(rule_id);
                }
            }
        }
    }

    /// Collects all candidate rules whose domain bucket matches `request_host`
    /// (walking every domain suffix `a.b.c` -> `b.c` -> `c`), plus global rules.
    fn collect_candidates<'a>(&'a self, request_host: &str, out: &mut Vec<&'a CompiledDnrRule>) {
        if !self.enabled {
            return;
        }
        let mut seen_multi = false;
        let host_clean = request_host.trim_end_matches('.');
        if !host_clean.is_empty() && !self.domain_buckets.is_empty() {
            let mut slice = host_clean;
            loop {
                if let Some(ids) = self.domain_buckets.get(slice) {
                    for &rid in ids {
                        if let Some(r) = self.rules.get(&rid) {
                            if r.index_domains.len() > 1 {
                                seen_multi = true;
                            }
                            out.push(r);
                        }
                    }
                }
                match slice.find('.') {
                    Some(dot) => slice = &slice[dot + 1..],
                    None => break,
                }
            }
        }
        for &rid in &self.global_rules {
            if let Some(r) = self.rules.get(&rid) {
                out.push(r);
            }
        }
        // Deduplicate only if a rule had multiple `request_domains` matching the same host
        if seen_multi {
            let mut seen_ids = HashSet::with_capacity(out.len());
            out.retain(|r| seen_ids.insert(r.rule.id));
        }
    }
}

/// Network request context passed into `DnrRuleEngine::evaluate`.
#[derive(Debug, Clone)]
pub struct DnrRequestContext {
    pub request_id: u64,
    pub tab_id: u64,
    pub frame_id: u64,
    pub parent_frame_id: Option<u64>,
    /// Ordered ancestor frame IDs from root main frame down to immediate parent.
    pub ancestor_frame_ids: Vec<u64>,
    pub url: String,
    pub initiator_url: Option<String>,
    pub initiator_host: Option<String>,
    pub resource_type: ResourceType,
    pub method: RequestMethod,
    pub request_headers: Vec<(String, String)>,
    pub response_headers: Vec<(String, String)>,
    pub timestamp_ms: u64,
}

impl DnrRequestContext {
    /// Constructs a GET request context for `url` and `resource_type`.
    pub fn new(
        request_id: u64,
        tab_id: u64,
        frame_id: u64,
        url: impl Into<String>,
        resource_type: ResourceType,
    ) -> Self {
        Self {
            request_id,
            tab_id,
            frame_id,
            parent_frame_id: None,
            ancestor_frame_ids: Vec::new(),
            url: url.into(),
            initiator_url: None,
            initiator_host: None,
            resource_type,
            method: RequestMethod::Get,
            request_headers: Vec::new(),
            response_headers: Vec::new(),
            timestamp_ms: 0,
        }
    }

    /// Sets the initiator URL (extracting its host automatically).
    pub fn with_initiator(mut self, initiator_url: impl Into<String>) -> Self {
        let raw = initiator_url.into();
        let host = ParsedExtensionUrl::parse(&raw).ok().map(|u| u.host);
        self.initiator_url = Some(raw);
        self.initiator_host = host;
        self
    }

    /// Sets the parent frame and ancestor frame chain for iframe `AllowAllRequests` checks.
    pub fn with_frame_ancestors(mut self, parent_frame_id: u64, ancestors: Vec<u64>) -> Self {
        self.parent_frame_id = Some(parent_frame_id);
        self.ancestor_frame_ids = ancestors;
        self
    }

    /// Sets HTTP request method.
    pub fn with_method(mut self, method: RequestMethod) -> Self {
        self.method = method;
        self
    }

    /// Sets initial request headers.
    pub fn with_request_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.request_headers = headers;
        self
    }

    /// Sets initial response headers.
    pub fn with_response_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.response_headers = headers;
        self
    }
}

/// Record of a matched DNR rule for `declarativeNetRequestFeedback` (`getMatchedRules`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnrMatchFeedback {
    pub extension_id: ExtensionId,
    pub ruleset_id: String,
    pub ruleset_kind: DnrRulesetKind,
    pub rule_id: u32,
    pub priority: u32,
    pub tab_id: u64,
    pub request_id: u64,
    pub url: String,
    pub timestamp_ms: u64,
}

/// Terminal network decision produced by `DnrRuleEngine::evaluate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnrTerminalDecision {
    /// Request proceeds normally (either no rule matched or an `Allow`/`AllowAllRequests` won).
    Allow,
    /// Request is blocked by `(extension_id, rule_id)`.
    Block {
        extension_id: ExtensionId,
        rule_id: u32,
    },
    /// Request is redirected to `target_url` by `(extension_id, rule_id)`.
    Redirect {
        extension_id: ExtensionId,
        rule_id: u32,
        target_url: String,
    },
    /// Request scheme is upgraded to `https://` (`target_url`) by `(extension_id, rule_id)`.
    UpgradeScheme {
        extension_id: ExtensionId,
        rule_id: u32,
        target_url: String,
    },
}

/// Complete result of evaluating all active DNR rulesets against a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnrEvaluationResult {
    pub decision: DnrTerminalDecision,
    pub modified_request_headers: Vec<(String, String)>,
    pub modified_response_headers: Vec<(String, String)>,
    pub matched_rules: Vec<DnrMatchFeedback>,
    pub allow_all_requests_applied: bool,
}

/// Frame-level `AllowAllRequests` allowlist entry recorded when a frame navigation
/// matches an `AllowAllRequests` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FrameAllowlistEntry {
    priority: u32,
    rule_id: u32,
    ruleset_id: String,
    ruleset_kind: DnrRulesetKind,
}

/// Per-extension DNR state (static rulesets, dynamic ruleset, session ruleset,
/// and per-frame `AllowAllRequests` hierarchy).
#[derive(Debug, Clone)]
struct ExtensionDnrState {
    static_rulesets: BTreeMap<String, DnrRuleset>,
    dynamic_ruleset: DnrRuleset,
    session_ruleset: DnrRuleset,
    /// Active `AllowAllRequests` grants keyed by `(tab_id, frame_id)`.
    frame_allowlists: HashMap<(u64, u64), FrameAllowlistEntry>,
}

impl ExtensionDnrState {
    fn new() -> Self {
        Self {
            static_rulesets: BTreeMap::new(),
            dynamic_ruleset: DnrRuleset::new("_dynamic", DnrRulesetKind::Dynamic, true),
            session_ruleset: DnrRuleset::new("_session", DnrRulesetKind::Session, true),
            frame_allowlists: HashMap::new(),
        }
    }

    fn total_regex_rules(&self) -> usize {
        let static_rx: usize = self
            .static_rulesets
            .values()
            .filter(|rs| rs.enabled)
            .map(|rs| rs.regex_count)
            .sum();
        static_rx + self.dynamic_ruleset.regex_count + self.session_ruleset.regex_count
    }

    fn total_enabled_static_rules(&self) -> usize {
        self.static_rulesets
            .values()
            .filter(|rs| rs.enabled)
            .map(|rs| rs.rules.len())
            .sum()
    }

    fn enabled_static_ruleset_count(&self) -> usize {
        self.static_rulesets.values().filter(|rs| rs.enabled).count()
    }
}

/// Candidate terminal match used during priority comparison.
#[derive(Debug, Clone)]
struct TerminalMatchCandidate {
    extension_id: ExtensionId,
    install_order: u64,
    ruleset_id: String,
    ruleset_kind: DnrRulesetKind,
    rule_id: u32,
    priority: u32,
    action: DnrAction,
    redirect_target: Option<String>,
}

impl TerminalMatchCandidate {
    /// Comparison key for same-extension precedence:
    /// higher `priority`, then higher `action.tie_break_rank()`, then higher `ruleset_kind`,
    /// then lower `rule_id`.
    fn same_ext_rank(&self) -> (u32, u8, u8, std::cmp::Reverse<u32>) {
        (
            self.priority,
            self.action.tie_break_rank(),
            self.ruleset_kind.precedence_rank(),
            std::cmp::Reverse(self.rule_id),
        )
    }
}

/// Candidate header modification collected during DNR evaluation.
#[derive(Debug, Clone)]
struct HeaderModCandidate {
    priority: u32,
    install_order: u64,
    ruleset_kind: DnrRulesetKind,
    rule_id: u32,
    mod_info: ModifyHeaderInfo,
}

/// Complete `chrome.declarativeNetRequest` engine supporting Static, Dynamic,
/// and Session rulesets, Chrome quota enforcement, `AllowAllRequests` frame
/// hierarchies, `ModifyHeaders` merging, URL transforms, and 10,000+ rule indexing.
#[derive(Debug)]
pub struct DnrRuleEngine {
    quotas: DnrQuotaConfig,
    extensions: BTreeMap<ExtensionId, ExtensionDnrState>,
    feedback_log: VecDeque<DnrMatchFeedback>,
    max_feedback_entries: usize,
}

impl Default for DnrRuleEngine {
    fn default() -> Self {
        Self::new(DnrQuotaConfig::default())
    }
}

impl DnrRuleEngine {
    /// Creates a new `DnrRuleEngine` with the given quota configuration.
    pub fn new(quotas: DnrQuotaConfig) -> Self {
        Self {
            quotas,
            extensions: BTreeMap::new(),
            feedback_log: VecDeque::new(),
            max_feedback_entries: 4096,
        }
    }

    /// Returns the active quota configuration.
    pub fn quotas(&self) -> &DnrQuotaConfig {
        &self.quotas
    }

    /// Registers a static ruleset for `ext_id` (from `manifest.json` `rule_resources`).
    pub fn register_static_ruleset(
        &mut self,
        ext_id: &ExtensionId,
        ruleset_id: impl Into<String>,
        enabled: bool,
        rules: Vec<DnrRule>,
    ) -> Mv3Result<()> {
        let rs_id = ruleset_id.into();
        let state = self
            .extensions
            .entry(ext_id.clone())
            .or_insert_with(ExtensionDnrState::new);

        if !state.static_rulesets.contains_key(&rs_id)
            && state.static_rulesets.len() + 1 > self.quotas.max_static_rulesets
        {
            return Err(Mv3Error::QuotaExceeded {
                resource: "static_rulesets".to_string(),
                limit: self.quotas.max_static_rulesets,
                attempted: state.static_rulesets.len() + 1,
            });
        }

        // Compile and check duplicates
        let mut compiled_map = BTreeMap::new();
        let mut new_regex_count = 0usize;
        for rule in rules {
            if compiled_map.contains_key(&rule.id) {
                return Err(Mv3Error::DuplicateRuleId(rule.id));
            }
            let compiled = CompiledDnrRule::compile(rule)?;
            if compiled.compiled_regex.is_some() {
                new_regex_count += 1;
            }
            compiled_map.insert(compiled.rule.id, compiled);
        }

        if enabled {
            let existing_enabled = state.enabled_static_ruleset_count()
                - usize::from(state.static_rulesets.get(&rs_id).is_some_and(|r| r.enabled));
            if existing_enabled + 1 > self.quotas.max_enabled_static_rulesets {
                return Err(Mv3Error::QuotaExceeded {
                    resource: "enabled_static_rulesets".to_string(),
                    limit: self.quotas.max_enabled_static_rulesets,
                    attempted: existing_enabled + 1,
                });
            }
            let existing_static_rules = state.total_enabled_static_rules()
                - state
                    .static_rulesets
                    .get(&rs_id)
                    .filter(|r| r.enabled)
                    .map_or(0, |r| r.rules.len());
            if existing_static_rules + compiled_map.len() > self.quotas.max_static_rules {
                return Err(Mv3Error::QuotaExceeded {
                    resource: "static_rules".to_string(),
                    limit: self.quotas.max_static_rules,
                    attempted: existing_static_rules + compiled_map.len(),
                });
            }
            let existing_rx = state.total_regex_rules()
                - state
                    .static_rulesets
                    .get(&rs_id)
                    .filter(|r| r.enabled)
                    .map_or(0, |r| r.regex_count);
            if existing_rx + new_regex_count > self.quotas.max_regex_rules {
                return Err(Mv3Error::QuotaExceeded {
                    resource: "regex_rules".to_string(),
                    limit: self.quotas.max_regex_rules,
                    attempted: existing_rx + new_regex_count,
                });
            }
        }

        let mut ruleset = DnrRuleset::new(rs_id.clone(), DnrRulesetKind::Static, enabled);
        ruleset.rules = compiled_map;
        ruleset.rebuild_index();
        state.static_rulesets.insert(rs_id, ruleset);
        Ok(())
    }

    /// Toggles static rulesets on/off atomically (`chrome.declarativeNetRequest.updateEnabledRulesets`).
    pub fn update_enabled_static_rulesets(
        &mut self,
        ext_id: &ExtensionId,
        enable_ids: &[&str],
        disable_ids: &[&str],
    ) -> Mv3Result<()> {
        let state = self
            .extensions
            .get_mut(ext_id)
            .ok_or_else(|| Mv3Error::ExtensionNotFound(ext_id.to_string()))?;

        for &id in enable_ids.iter().chain(disable_ids.iter()) {
            if !state.static_rulesets.contains_key(id) {
                return Err(Mv3Error::RulesetNotFound(id.to_string()));
            }
        }

        // Compute resulting enabled set to verify quotas atomically before mutating
        let mut projected_enabled = 0usize;
        let mut projected_rules = 0usize;
        let mut projected_rx =
            state.dynamic_ruleset.regex_count + state.session_ruleset.regex_count;

        for (id, rs) in &state.static_rulesets {
            let will_be_enabled = if disable_ids.contains(&id.as_str()) {
                false
            } else if enable_ids.contains(&id.as_str()) {
                true
            } else {
                rs.enabled
            };
            if will_be_enabled {
                projected_enabled += 1;
                projected_rules += rs.rules.len();
                projected_rx += rs.regex_count;
            }
        }

        if projected_enabled > self.quotas.max_enabled_static_rulesets {
            return Err(Mv3Error::QuotaExceeded {
                resource: "enabled_static_rulesets".to_string(),
                limit: self.quotas.max_enabled_static_rulesets,
                attempted: projected_enabled,
            });
        }
        if projected_rules > self.quotas.max_static_rules {
            return Err(Mv3Error::QuotaExceeded {
                resource: "static_rules".to_string(),
                limit: self.quotas.max_static_rules,
                attempted: projected_rules,
            });
        }
        if projected_rx > self.quotas.max_regex_rules {
            return Err(Mv3Error::QuotaExceeded {
                resource: "regex_rules".to_string(),
                limit: self.quotas.max_regex_rules,
                attempted: projected_rx,
            });
        }

        for &id in disable_ids {
            if let Some(rs) = state.static_rulesets.get_mut(id) {
                rs.enabled = false;
            }
        }
        for &id in enable_ids {
            if let Some(rs) = state.static_rulesets.get_mut(id) {
                rs.enabled = true;
            }
        }
        Ok(())
    }

    /// Updates dynamic rules (`chrome.declarativeNetRequest.updateDynamicRules`).
    pub fn update_dynamic_rules(
        &mut self,
        ext_id: &ExtensionId,
        remove_rule_ids: &[u32],
        add_rules: Vec<DnrRule>,
    ) -> Mv3Result<()> {
        self.update_mutable_ruleset(ext_id, DnrRulesetKind::Dynamic, remove_rule_ids, add_rules)
    }

    /// Updates session rules (`chrome.declarativeNetRequest.updateSessionRules`).
    pub fn update_session_rules(
        &mut self,
        ext_id: &ExtensionId,
        remove_rule_ids: &[u32],
        add_rules: Vec<DnrRule>,
    ) -> Mv3Result<()> {
        self.update_mutable_ruleset(ext_id, DnrRulesetKind::Session, remove_rule_ids, add_rules)
    }

    fn update_mutable_ruleset(
        &mut self,
        ext_id: &ExtensionId,
        kind: DnrRulesetKind,
        remove_rule_ids: &[u32],
        add_rules: Vec<DnrRule>,
    ) -> Mv3Result<()> {
        let state = self
            .extensions
            .entry(ext_id.clone())
            .or_insert_with(ExtensionDnrState::new);

        let remove_set: HashSet<u32> = remove_rule_ids.iter().copied().collect();

        // Pre-compile and validate all added rules before any mutation (atomic update)
        let mut compiled_adds = Vec::with_capacity(add_rules.len());
        let mut add_ids = HashSet::with_capacity(add_rules.len());
        let mut added_rx = 0usize;
        let mut added_unsafe = 0usize;

        for rule in add_rules {
            if !add_ids.insert(rule.id) {
                return Err(Mv3Error::DuplicateRuleId(rule.id));
            }
            let compiled = CompiledDnrRule::compile(rule)?;
            if compiled.compiled_regex.is_some() {
                added_rx += 1;
            }
            if compiled.rule.action.is_unsafe_action() {
                added_unsafe += 1;
            }
            compiled_adds.push(compiled);
        }

        let target_rs = match kind {
            DnrRulesetKind::Dynamic => &state.dynamic_ruleset,
            DnrRulesetKind::Session => &state.session_ruleset,
            DnrRulesetKind::Static => {
                return Err(Mv3Error::RuleValidation(
                    "static rulesets cannot be mutated via dynamic/session API".to_string(),
                ));
            }
        };

        // Check for ID collision with surviving rules
        for c in &compiled_adds {
            if target_rs.rules.contains_key(&c.rule.id) && !remove_set.contains(&c.rule.id) {
                return Err(Mv3Error::DuplicateRuleId(c.rule.id));
            }
        }

        let mut surviving_count = 0usize;
        let mut surviving_rx = 0usize;
        let mut surviving_unsafe = 0usize;
        for (&rid, existing) in &target_rs.rules {
            if !remove_set.contains(&rid) {
                surviving_count += 1;
                if existing.compiled_regex.is_some() {
                    surviving_rx += 1;
                }
                if existing.rule.action.is_unsafe_action() {
                    surviving_unsafe += 1;
                }
            }
        }

        let new_count = surviving_count + compiled_adds.len();
        let count_limit = match kind {
            DnrRulesetKind::Dynamic => self.quotas.max_dynamic_rules,
            DnrRulesetKind::Session => self.quotas.max_session_rules,
            DnrRulesetKind::Static => self.quotas.max_static_rules,
        };
        if new_count > count_limit {
            return Err(Mv3Error::QuotaExceeded {
                resource: match kind {
                    DnrRulesetKind::Dynamic => "dynamic_rules".to_string(),
                    DnrRulesetKind::Session => "session_rules".to_string(),
                    DnrRulesetKind::Static => "static_rules".to_string(),
                },
                limit: count_limit,
                attempted: new_count,
            });
        }

        if kind == DnrRulesetKind::Dynamic
            && surviving_unsafe + added_unsafe > self.quotas.max_unsafe_dynamic_rules
        {
            return Err(Mv3Error::QuotaExceeded {
                resource: "unsafe_dynamic_rules".to_string(),
                limit: self.quotas.max_unsafe_dynamic_rules,
                attempted: surviving_unsafe + added_unsafe,
            });
        }

        let other_rx = state.total_regex_rules() - target_rs.regex_count;
        if other_rx + surviving_rx + added_rx > self.quotas.max_regex_rules {
            return Err(Mv3Error::QuotaExceeded {
                resource: "regex_rules".to_string(),
                limit: self.quotas.max_regex_rules,
                attempted: other_rx + surviving_rx + added_rx,
            });
        }

        // Commit atomically
        let target_rs_mut = match kind {
            DnrRulesetKind::Dynamic => &mut state.dynamic_ruleset,
            DnrRulesetKind::Session => &mut state.session_ruleset,
            DnrRulesetKind::Static => unreachable!(),
        };
        for rid in remove_rule_ids {
            target_rs_mut.rules.remove(rid);
        }
        for c in compiled_adds {
            target_rs_mut.rules.insert(c.rule.id, c);
        }
        target_rs_mut.rebuild_index();
        Ok(())
    }

    /// Returns the number of active rules (enabled static + dynamic + session) for `ext_id`.
    pub fn active_rule_count(&self, ext_id: &ExtensionId) -> usize {
        let Some(state) = self.extensions.get(ext_id) else {
            return 0;
        };
        state.total_enabled_static_rules()
            + state.dynamic_ruleset.rules.len()
            + state.session_ruleset.rules.len()
    }

    /// Clears all session rules across all extensions (called on browser restart).
    pub fn clear_all_session_rules(&mut self) {
        for state in self.extensions.values_mut() {
            state.session_ruleset.rules.clear();
            state.session_ruleset.rebuild_index();
        }
    }

    /// Removes all DNR state for an uninstalled extension.
    pub fn remove_extension(&mut self, ext_id: &ExtensionId) {
        self.extensions.remove(ext_id);
    }

    /// Clears frame `AllowAllRequests` entries for a tab/frame on navigation or close.
    pub fn clear_frame_allowlist(&mut self, tab_id: u64, frame_id: u64) {
        for state in self.extensions.values_mut() {
            state.frame_allowlists.remove(&(tab_id, frame_id));
        }
    }

    /// Clears all frame `AllowAllRequests` entries for a closed tab.
    pub fn clear_tab_allowlists(&mut self, tab_id: u64) {
        for state in self.extensions.values_mut() {
            state.frame_allowlists.retain(|&(tid, _), _| tid != tab_id);
        }
    }

    /// Evaluates all enabled extensions' DNR rules against `ctx`, enforcing host
    /// permissions via `registry` and maintaining `AllowAllRequests` frame hierarchies.
    pub fn evaluate(
        &mut self,
        ctx: &DnrRequestContext,
        registry: &ExtensionRegistry,
    ) -> Mv3Result<DnrEvaluationResult> {
        let parsed_url = ParsedExtensionUrl::parse(&ctx.url)?;
        let enabled_exts = registry.enabled_extensions();

        let mut winning_terminal: Option<TerminalMatchCandidate> = None;
        let mut req_header_mods: Vec<HeaderModCandidate> = Vec::new();
        let mut resp_header_mods: Vec<HeaderModCandidate> = Vec::new();
        let mut matched_feedback: Vec<DnrMatchFeedback> = Vec::new();
        let mut allow_all_applied = false;

        // If this is a frame navigation, clear previous frame allowlist for (tab_id, frame_id)
        if matches!(ctx.resource_type, ResourceType::MainFrame | ResourceType::SubFrame) {
            for ext in &enabled_exts {
                if let Some(state) = self.extensions.get_mut(&ext.id) {
                    state.frame_allowlists.remove(&(ctx.tab_id, ctx.frame_id));
                }
            }
        }

        for ext in enabled_exts {
            // Extension must hold a DNR permission to participate
            let has_dnr = ext.has_permission(&Permission::DeclarativeNetRequest)
                || ext.has_permission(&Permission::DeclarativeNetRequestWithHostAccess);
            if !has_dnr {
                continue;
            }
            let Some(state) = self.extensions.get_mut(&ext.id) else {
                continue;
            };

            // Determine strongest inherited `AllowAllRequests` priority from current or ancestor frames
            let mut inherited_allow_all: Option<FrameAllowlistEntry> = None;
            let mut check_frames = Vec::with_capacity(ctx.ancestor_frame_ids.len() + 2);
            check_frames.push(ctx.frame_id);
            if let Some(pf) = ctx.parent_frame_id {
                check_frames.push(pf);
            }
            check_frames.extend_from_slice(&ctx.ancestor_frame_ids);
            for fid in check_frames {
                if let Some(entry) = state.frame_allowlists.get(&(ctx.tab_id, fid)) {
                    let replace = inherited_allow_all
                        .as_ref()
                        .is_none_or(|cur| entry.priority > cur.priority);
                    if replace {
                        inherited_allow_all = Some(entry.clone());
                    }
                }
            }

            let mut ext_best_terminal: Option<TerminalMatchCandidate> = None;
            let mut candidates: Vec<(&str, DnrRulesetKind, &CompiledDnrRule)> = Vec::new();

            // Gather indexed candidates from Session, Dynamic, and enabled Static rulesets
            {
                let mut buf = Vec::new();
                state.session_ruleset.collect_candidates(&parsed_url.host, &mut buf);
                for c in buf.drain(..) {
                    candidates.push((state.session_ruleset.id.as_str(), state.session_ruleset.kind, c));
                }
                state.dynamic_ruleset.collect_candidates(&parsed_url.host, &mut buf);
                for c in buf.drain(..) {
                    candidates.push((state.dynamic_ruleset.id.as_str(), state.dynamic_ruleset.kind, c));
                }
                for rs in state.static_rulesets.values() {
                    if !rs.enabled {
                        continue;
                    }
                    rs.collect_candidates(&parsed_url.host, &mut buf);
                    for c in buf.drain(..) {
                        candidates.push((rs.id.as_str(), rs.kind, c));
                    }
                }
            }

            let mut ext_allow_all_match: Option<(u32, u32, String, DnrRulesetKind)> = None;
            let mut ext_header_matches: Vec<(u32, DnrRulesetKind, u32, String, &DnrAction)> =
                Vec::new();

            for (rs_id, rs_kind, compiled) in candidates {
                if !compiled.matches(ctx, &parsed_url) {
                    continue;
                }

                // Host permission gate:
                // - `declarativeNetRequestWithHostAccess` requires host permission for ALL actions
                // - `declarativeNetRequest` still requires host permission for Redirect (non-ext) & ModifyHeaders
                let needs_host = !ext.has_permission(&Permission::DeclarativeNetRequest)
                    || compiled.rule.action.requires_host_permission();
                if needs_host && !ext.can_access_url(&parsed_url, Some(ctx.tab_id)) {
                    continue;
                }

                match &compiled.rule.action {
                    DnrAction::ModifyHeaders { .. } => {
                        ext_header_matches.push((
                            compiled.rule.priority,
                            rs_kind,
                            compiled.rule.id,
                            rs_id.to_string(),
                            &compiled.rule.action,
                        ));
                    }
                    DnrAction::UpgradeScheme => {
                        if !matches!(parsed_url.scheme.as_str(), "http" | "ftp") {
                            continue;
                        }
                        let mut upgraded = parsed_url.clone();
                        upgraded.scheme = "https".to_string();
                        if upgraded.port == Some(80) || upgraded.port == Some(21) {
                            upgraded.port = None;
                        }
                        let cand = TerminalMatchCandidate {
                            extension_id: ext.id.clone(),
                            install_order: ext.install_order,
                            ruleset_id: rs_id.to_string(),
                            ruleset_kind: rs_kind,
                            rule_id: compiled.rule.id,
                            priority: compiled.rule.priority,
                            action: compiled.rule.action.clone(),
                            redirect_target: Some(upgraded.to_url_string()),
                        };
                        if ext_best_terminal
                            .as_ref()
                            .is_none_or(|cur| cand.same_ext_rank() > cur.same_ext_rank())
                        {
                            ext_best_terminal = Some(cand);
                        }
                    }
                    DnrAction::Redirect(spec) => {
                        let target = match resolve_redirect_target(
                            spec,
                            &ext.id,
                            &parsed_url,
                            &ctx.url,
                            compiled.compiled_regex.as_ref(),
                        ) {
                            Ok(Some(t)) if t != ctx.url => t,
                            _ => continue,
                        };
                        let cand = TerminalMatchCandidate {
                            extension_id: ext.id.clone(),
                            install_order: ext.install_order,
                            ruleset_id: rs_id.to_string(),
                            ruleset_kind: rs_kind,
                            rule_id: compiled.rule.id,
                            priority: compiled.rule.priority,
                            action: compiled.rule.action.clone(),
                            redirect_target: Some(target),
                        };
                        if ext_best_terminal
                            .as_ref()
                            .is_none_or(|cur| cand.same_ext_rank() > cur.same_ext_rank())
                        {
                            ext_best_terminal = Some(cand);
                        }
                    }
                    DnrAction::AllowAllRequests => {
                        let cand = TerminalMatchCandidate {
                            extension_id: ext.id.clone(),
                            install_order: ext.install_order,
                            ruleset_id: rs_id.to_string(),
                            ruleset_kind: rs_kind,
                            rule_id: compiled.rule.id,
                            priority: compiled.rule.priority,
                            action: DnrAction::AllowAllRequests,
                            redirect_target: None,
                        };
                        if ext_best_terminal
                            .as_ref()
                            .is_none_or(|cur| cand.same_ext_rank() > cur.same_ext_rank())
                        {
                            ext_best_terminal = Some(cand);
                        }
                        if ext_allow_all_match
                            .as_ref()
                            .is_none_or(|(p, _, _, _)| compiled.rule.priority > *p)
                        {
                            ext_allow_all_match = Some((
                                compiled.rule.priority,
                                compiled.rule.id,
                                rs_id.to_string(),
                                rs_kind,
                            ));
                        }
                    }
                    DnrAction::Block | DnrAction::Allow => {
                        let cand = TerminalMatchCandidate {
                            extension_id: ext.id.clone(),
                            install_order: ext.install_order,
                            ruleset_id: rs_id.to_string(),
                            ruleset_kind: rs_kind,
                            rule_id: compiled.rule.id,
                            priority: compiled.rule.priority,
                            action: compiled.rule.action.clone(),
                            redirect_target: None,
                        };
                        if ext_best_terminal
                            .as_ref()
                            .is_none_or(|cur| cand.same_ext_rank() > cur.same_ext_rank())
                        {
                            ext_best_terminal = Some(cand);
                        }
                    }
                }
            }

            // Record frame AllowAllRequests if this frame navigation matched AllowAllRequests
            // and was not beaten by a strictly higher-priority Block/Redirect rule
            if let Some((prio, rid, rs_id, rs_kind)) = ext_allow_all_match {
                let beaten = ext_best_terminal.as_ref().is_some_and(|best| {
                    !matches!(best.action, DnrAction::Allow | DnrAction::AllowAllRequests)
                        && best.priority > prio
                });
                if !beaten {
                    state.frame_allowlists.insert(
                        (ctx.tab_id, ctx.frame_id),
                        FrameAllowlistEntry {
                            priority: prio,
                            rule_id: rid,
                            ruleset_id: rs_id,
                            ruleset_kind: rs_kind,
                        },
                    );
                    allow_all_applied = true;
                }
            }

            // Apply inherited frame AllowAllRequests against this extension's terminal & header matches
            if let Some(ref inherited) = inherited_allow_all {
                let suppresses_terminal = ext_best_terminal.as_ref().is_some_and(|best| {
                    !matches!(best.action, DnrAction::Allow | DnrAction::AllowAllRequests)
                        && inherited.priority >= best.priority
                });
                if suppresses_terminal {
                    allow_all_applied = true;
                    ext_best_terminal = Some(TerminalMatchCandidate {
                        extension_id: ext.id.clone(),
                        install_order: ext.install_order,
                        ruleset_id: inherited.ruleset_id.clone(),
                        ruleset_kind: inherited.ruleset_kind,
                        rule_id: inherited.rule_id,
                        priority: inherited.priority,
                        action: DnrAction::AllowAllRequests,
                        redirect_target: None,
                    });
                }
                // Also suppress lower-or-equal-priority ModifyHeaders from this extension
                ext_header_matches.retain(|(prio, _, _, _, _)| *prio > inherited.priority);
            }

            // Collect surviving ModifyHeaders candidates for this extension
            for (prio, rs_kind, rid, rs_id, action) in ext_header_matches {
                if let DnrAction::ModifyHeaders {
                    request_headers,
                    response_headers,
                } = action
                {
                    for h in request_headers {
                        req_header_mods.push(HeaderModCandidate {
                            priority: prio,
                            install_order: ext.install_order,
                            ruleset_kind: rs_kind,
                            rule_id: rid,
                            mod_info: h.clone(),
                        });
                    }
                    for h in response_headers {
                        resp_header_mods.push(HeaderModCandidate {
                            priority: prio,
                            install_order: ext.install_order,
                            ruleset_kind: rs_kind,
                            rule_id: rid,
                            mod_info: h.clone(),
                        });
                    }
                    matched_feedback.push(DnrMatchFeedback {
                        extension_id: ext.id.clone(),
                        ruleset_id: rs_id,
                        ruleset_kind: rs_kind,
                        rule_id: rid,
                        priority: prio,
                        tab_id: ctx.tab_id,
                        request_id: ctx.request_id,
                        url: ctx.url.clone(),
                        timestamp_ms: ctx.timestamp_ms,
                    });
                }
            }

            // Merge this extension's terminal winner into cross-extension decision
            if let Some(best) = ext_best_terminal {
                matched_feedback.push(DnrMatchFeedback {
                    extension_id: best.extension_id.clone(),
                    ruleset_id: best.ruleset_id.clone(),
                    ruleset_kind: best.ruleset_kind,
                    rule_id: best.rule_id,
                    priority: best.priority,
                    tab_id: ctx.tab_id,
                    request_id: ctx.request_id,
                    url: ctx.url.clone(),
                    timestamp_ms: ctx.timestamp_ms,
                });

                // Cross-extension precedence:
                // An Allow/AllowAllRequests only exempts the extension that declared it;
                // across extensions, Block > Redirect/UpgradeScheme, tie-break by most recently installed.
                if !matches!(best.action, DnrAction::Allow | DnrAction::AllowAllRequests) {
                    let take = match &winning_terminal {
                        None => true,
                        Some(cur) => {
                            let cur_is_block = matches!(cur.action, DnrAction::Block);
                            let new_is_block = matches!(best.action, DnrAction::Block);
                            (new_is_block, best.install_order) > (cur_is_block, cur.install_order)
                        }
                    };
                    if take {
                        winning_terminal = Some(best);
                    }
                }
            }
        }

        // Persist feedback into ring buffer
        for fb in &matched_feedback {
            if self.feedback_log.len() >= self.max_feedback_entries {
                self.feedback_log.pop_front();
            }
            self.feedback_log.push_back(fb.clone());
        }

        let decision = match winning_terminal {
            None => DnrTerminalDecision::Allow,
            Some(w) => match w.action {
                DnrAction::Block => DnrTerminalDecision::Block {
                    extension_id: w.extension_id,
                    rule_id: w.rule_id,
                },
                DnrAction::Redirect(_) => DnrTerminalDecision::Redirect {
                    extension_id: w.extension_id,
                    rule_id: w.rule_id,
                    target_url: w.redirect_target.unwrap_or_else(|| ctx.url.clone()),
                },
                DnrAction::UpgradeScheme => DnrTerminalDecision::UpgradeScheme {
                    extension_id: w.extension_id,
                    rule_id: w.rule_id,
                    target_url: w.redirect_target.unwrap_or_else(|| ctx.url.clone()),
                },
                DnrAction::Allow | DnrAction::AllowAllRequests | DnrAction::ModifyHeaders { .. } => {
                    DnrTerminalDecision::Allow
                }
            },
        };

        let modified_request_headers =
            apply_header_modifications(&ctx.request_headers, req_header_mods);
        let modified_response_headers =
            apply_header_modifications(&ctx.response_headers, resp_header_mods);

        Ok(DnrEvaluationResult {
            decision,
            modified_request_headers,
            modified_response_headers,
            matched_rules: matched_feedback,
            allow_all_requests_applied: allow_all_applied,
        })
    }

    /// Retrieves matched-rule feedback for `ext_id` (requires `declarativeNetRequestFeedback`
    /// permission, optionally filtered by `tab_id` and `min_timestamp_ms`).
    pub fn get_matched_rules(
        &self,
        ext_id: &ExtensionId,
        registry: &ExtensionRegistry,
        tab_id: Option<u64>,
        min_timestamp_ms: Option<u64>,
    ) -> Mv3Result<Vec<DnrMatchFeedback>> {
        let ext = registry
            .get(ext_id)
            .ok_or_else(|| Mv3Error::ExtensionNotFound(ext_id.to_string()))?;
        if !ext.has_permission(&Permission::DeclarativeNetRequestFeedback) {
            return Err(Mv3Error::PermissionDenied(format!(
                "extension '{ext_id}' requires 'declarativeNetRequestFeedback' for getMatchedRules"
            )));
        }
        Ok(self
            .feedback_log
            .iter()
            .filter(|fb| {
                &fb.extension_id == ext_id
                    && tab_id.is_none_or(|tid| fb.tab_id == tid)
                    && min_timestamp_ms.is_none_or(|ts| fb.timestamp_ms >= ts)
            })
            .cloned()
            .collect())
    }
}

fn resolve_redirect_target(
    spec: &RedirectSpec,
    ext_id: &ExtensionId,
    parsed_url: &ParsedExtensionUrl,
    raw_url: &str,
    compiled_regex: Option<&DnrRegex>,
) -> Mv3Result<Option<String>> {
    match spec {
        RedirectSpec::Url(u) => Ok(Some(u.clone())),
        RedirectSpec::ExtensionPath(p) => Ok(Some(ext_id.resolve_resource_url(p))),
        RedirectSpec::Transform(tf) => tf.apply(parsed_url).map(Some),
        RedirectSpec::RegexSubstitution(template) => {
            let Some(rx) = compiled_regex else {
                return Ok(None);
            };
            Ok(rx.substitute(raw_url, template))
        }
    }
}

/// Applies Chrome MV3 `ModifyHeaders` merging semantics:
/// - Sort modifications by descending `(priority, install_order, ruleset_kind, Reverse(rule_id))`.
/// - For each header name (case-insensitive):
///   - The highest-priority `Remove` removes the header and blocks all lower-priority ops on it.
///   - The highest-priority `Set` sets the header value and blocks lower-priority `Set`/`Remove`.
///   - `Append` operations with priority >= the winning `Set` (or if no `Set`/`Remove` blocked them)
///     append their values in priority order.
fn apply_header_modifications(
    initial: &[(String, String)],
    mut mods: Vec<HeaderModCandidate>,
) -> Vec<(String, String)> {
    if mods.is_empty() {
        return initial.to_vec();
    }
    mods.sort_by(|a, b| {
        let ka = (
            a.priority,
            a.install_order,
            a.ruleset_kind.precedence_rank(),
            std::cmp::Reverse(a.rule_id),
        );
        let kb = (
            b.priority,
            b.install_order,
            b.ruleset_kind.precedence_rank(),
            std::cmp::Reverse(b.rule_id),
        );
        kb.cmp(&ka)
    });

    // Group modifications by lowercase header name preserving priority order
    let mut by_header: BTreeMap<String, (String, Vec<HeaderModCandidate>)> = BTreeMap::new();
    for m in mods {
        let lower = m.mod_info.header.to_ascii_lowercase();
        by_header
            .entry(lower)
            .or_insert_with(|| (m.mod_info.header.clone(), Vec::new()))
            .1
            .push(m);
    }

    let mut result: Vec<(String, String)> = initial.to_vec();

    for (lower_name, (canonical_name, ops)) in by_header {
        // Walk from highest priority to lowest priority:
        // - If we hit Remove first -> header is removed; stop.
        // - If we hit Set first -> header is replaced by Set value + any higher-priority Appends; stop.
        // - Any Append encountered before Remove/Set is collected.
        let mut appends_before_terminal: Vec<String> = Vec::new();
        let mut set_value: Option<String> = None;
        let mut removed = false;

        for op in ops {
            match op.mod_info.operation {
                HeaderOperation::Remove => {
                    removed = true;
                    break;
                }
                HeaderOperation::Set => {
                    set_value = op.mod_info.value;
                    break;
                }
                HeaderOperation::Append => {
                    if let Some(v) = op.mod_info.value {
                        appends_before_terminal.push(v);
                    }
                }
            }
        }

        if removed {
            result.retain(|(k, _)| !k.eq_ignore_ascii_case(&lower_name));
            // Higher-priority Appends before a lower-priority Remove still apply
            for v in appends_before_terminal {
                result.push((canonical_name.clone(), v));
            }
        } else if let Some(val) = set_value {
            result.retain(|(k, _)| !k.eq_ignore_ascii_case(&lower_name));
            result.push((canonical_name.clone(), val));
            for v in appends_before_terminal {
                result.push((canonical_name.clone(), v));
            }
        } else {
            // Pure Appends onto existing headers
            for v in appends_before_terminal {
                result.push((canonical_name.clone(), v));
            }
        }
    }

    result
}

// ============================================================================
// Section 12: Content Script Scheduler & Isolated-World Security Guard
// ============================================================================

/// Navigation context for a single frame (main frame or iframe) used by
/// `ContentScriptScheduler` to compute a `ContentScriptInjectionPlan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameNavigationContext {
    pub tab_id: u64,
    pub frame_id: u64,
    pub parent_frame_id: Option<u64>,
    pub is_main_frame: bool,
    pub url: String,
    /// Origin URL of the creator/parent frame (used for `match_about_blank` / `match_origin_as_fallback`
    /// when `url` is `about:blank`, `about:srcdoc`, `blob:`, or `data:`).
    pub precursor_origin_url: Option<String>,
}

impl FrameNavigationContext {
    /// Constructs a main-frame navigation context.
    pub fn main_frame(tab_id: u64, frame_id: u64, url: impl Into<String>) -> Self {
        Self {
            tab_id,
            frame_id,
            parent_frame_id: None,
            is_main_frame: true,
            url: url.into(),
            precursor_origin_url: None,
        }
    }

    /// Constructs a sub-frame (`<iframe>`) navigation context.
    pub fn sub_frame(
        tab_id: u64,
        frame_id: u64,
        parent_frame_id: u64,
        url: impl Into<String>,
        precursor_origin_url: Option<String>,
    ) -> Self {
        Self {
            tab_id,
            frame_id,
            parent_frame_id: Some(parent_frame_id),
            is_main_frame: false,
            url: url.into(),
            precursor_origin_url,
        }
    }

    /// Returns whether this frame URL is `about:blank` or `about:srcdoc`.
    pub fn is_about_blank_or_srcdoc(&self) -> bool {
        let lower = self.url.to_ascii_lowercase();
        lower == "about:blank" || lower == "about:srcdoc"
    }

    /// Returns whether this frame has an opaque/fallback scheme (`about:`, `data:`, `blob:`, `filesystem:`).
    pub fn is_opaque_fallback_scheme(&self) -> bool {
        let lower = self.url.to_ascii_lowercase();
        lower == "about:blank"
            || lower == "about:srcdoc"
            || lower.starts_with("data:")
            || lower.starts_with("blob:")
    }
}

/// A dynamically registered content script (`chrome.scripting.registerContentScripts`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicContentScript {
    pub id: String,
    pub spec: ContentScriptSpec,
    pub persist_across_sessions: bool,
}

/// A single concrete injection entry scheduled for a frame at a specific `RunAt` phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectionEntry {
    pub extension_id: ExtensionId,
    /// `None` for manifest static content scripts, `Some(id)` for dynamic `chrome.scripting` scripts.
    pub dynamic_script_id: Option<String>,
    pub css_files: Vec<String>,
    pub js_files: Vec<String>,
    pub run_at: RunAt,
    pub world: ExecutionWorld,
}

/// Complete injection plan computed for a frame navigation, partitioned by `RunAt` phase.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContentScriptInjectionPlan {
    pub tab_id: u64,
    pub frame_id: u64,
    pub url: String,
    pub document_start: Vec<InjectionEntry>,
    pub document_end: Vec<InjectionEntry>,
    pub document_idle: Vec<InjectionEntry>,
}

impl ContentScriptInjectionPlan {
    /// Total number of scheduled injection entries across all three `RunAt` phases.
    pub fn total_injections(&self) -> usize {
        self.document_start.len() + self.document_end.len() + self.document_idle.len()
    }

    /// Returns entries for a specific `RunAt` phase.
    pub fn entries_for(&self, run_at: RunAt) -> &[InjectionEntry] {
        match run_at {
            RunAt::DocumentStart => &self.document_start,
            RunAt::DocumentEnd => &self.document_end,
            RunAt::DocumentIdle => &self.document_idle,
        }
    }

    fn push(&mut self, entry: InjectionEntry) {
        match entry.run_at {
            RunAt::DocumentStart => self.document_start.push(entry),
            RunAt::DocumentEnd => self.document_end.push(entry),
            RunAt::DocumentIdle => self.document_idle.push(entry),
        }
    }
}

/// Schedules static (manifest) and dynamic (`chrome.scripting`) content scripts
/// across main frames and iframes, enforcing `exclude_matches`, globs, `all_frames`,
/// `match_about_blank`, `match_origin_as_fallback`, and host permissions.
#[derive(Debug, Default)]
pub struct ContentScriptScheduler {
    /// Dynamic content scripts registered via `chrome.scripting.registerContentScripts`,
    /// keyed by `extension_id -> script_id -> DynamicContentScript`.
    dynamic_scripts: BTreeMap<ExtensionId, BTreeMap<String, DynamicContentScript>>,
}

impl ContentScriptScheduler {
    /// Creates an empty `ContentScriptScheduler`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers one or more dynamic content scripts for `ext_id`
    /// (requires `Permission::Scripting`).
    pub fn register_dynamic_scripts(
        &mut self,
        ext_id: &ExtensionId,
        scripts: Vec<DynamicContentScript>,
        registry: &ExtensionRegistry,
    ) -> Mv3Result<()> {
        let ext = registry
            .get(ext_id)
            .ok_or_else(|| Mv3Error::ExtensionNotFound(ext_id.to_string()))?;
        if !ext.has_permission(&Permission::Scripting) {
            return Err(Mv3Error::PermissionDenied(format!(
                "extension '{ext_id}' requires 'scripting' permission to register dynamic content scripts"
            )));
        }

        // Validate atomically before inserting
        let existing = self.dynamic_scripts.get(ext_id);
        let mut seen_new = HashSet::new();
        for s in &scripts {
            if s.id.trim().is_empty() || s.id.starts_with('_') {
                return Err(Mv3Error::ContentScriptError(format!(
                    "invalid dynamic content script id '{}'",
                    s.id
                )));
            }
            if !seen_new.insert(s.id.clone())
                || existing.is_some_and(|map| map.contains_key(&s.id))
            {
                return Err(Mv3Error::ContentScriptError(format!(
                    "duplicate dynamic content script id '{}'",
                    s.id
                )));
            }
            s.spec.validate()?;
        }

        let map = self.dynamic_scripts.entry(ext_id.clone()).or_default();
        for s in scripts {
            map.insert(s.id.clone(), s);
        }
        Ok(())
    }

    /// Unregisters dynamic content scripts by ID (or all if `ids` is `None`).
    pub fn unregister_dynamic_scripts(
        &mut self,
        ext_id: &ExtensionId,
        ids: Option<&[&str]>,
    ) -> usize {
        let Some(map) = self.dynamic_scripts.get_mut(ext_id) else {
            return 0;
        };
        match ids {
            None => {
                let n = map.len();
                map.clear();
                n
            }
            Some(list) => {
                let mut removed = 0;
                for &id in list {
                    if map.remove(id).is_some() {
                        removed += 1;
                    }
                }
                removed
            }
        }
    }

    /// Lists all dynamic content scripts registered by `ext_id`.
    pub fn list_dynamic_scripts(&self, ext_id: &ExtensionId) -> Vec<&DynamicContentScript> {
        self.dynamic_scripts
            .get(ext_id)
            .map(|m| m.values().collect())
            .unwrap_or_default()
    }

    /// Removes all dynamic content scripts for an uninstalled extension.
    pub fn remove_extension(&mut self, ext_id: &ExtensionId) {
        self.dynamic_scripts.remove(ext_id);
    }

    /// Computes the ordered `ContentScriptInjectionPlan` for a frame navigation.
    pub fn compute_injection_plan(
        &self,
        frame: &FrameNavigationContext,
        registry: &ExtensionRegistry,
    ) -> ContentScriptInjectionPlan {
        let mut plan = ContentScriptInjectionPlan {
            tab_id: frame.tab_id,
            frame_id: frame.frame_id,
            url: frame.url.clone(),
            document_start: Vec::new(),
            document_end: Vec::new(),
            document_idle: Vec::new(),
        };

        let parsed_frame_url = ParsedExtensionUrl::parse(&frame.url).ok();
        let parsed_precursor = frame
            .precursor_origin_url
            .as_deref()
            .and_then(|u| ParsedExtensionUrl::parse(u).ok());

        for ext in registry.enabled_extensions() {
            // Static manifest content scripts
            for spec in &ext.manifest.content_scripts {
                if content_script_matches_frame(
                    spec,
                    frame,
                    parsed_frame_url.as_ref(),
                    parsed_precursor.as_ref(),
                    ext,
                    false,
                ) {
                    plan.push(InjectionEntry {
                        extension_id: ext.id.clone(),
                        dynamic_script_id: None,
                        css_files: spec.css.clone(),
                        js_files: spec.js.clone(),
                        run_at: spec.run_at,
                        world: spec.world,
                    });
                }
            }

            // Dynamic `chrome.scripting.registerContentScripts` entries
            if let Some(dyn_map) = self.dynamic_scripts.get(&ext.id) {
                for dyn_script in dyn_map.values() {
                    if content_script_matches_frame(
                        &dyn_script.spec,
                        frame,
                        parsed_frame_url.as_ref(),
                        parsed_precursor.as_ref(),
                        ext,
                        true,
                    ) {
                        plan.push(InjectionEntry {
                            extension_id: ext.id.clone(),
                            dynamic_script_id: Some(dyn_script.id.clone()),
                            css_files: dyn_script.spec.css.clone(),
                            js_files: dyn_script.spec.js.clone(),
                            run_at: dyn_script.spec.run_at,
                            world: dyn_script.spec.world,
                        });
                    }
                }
            }
        }

        plan
    }

    /// Validates an imperative `chrome.scripting.executeScript` call against
    /// `frame`, checking `Permission::Scripting`, extension enabled state, and
    /// host permissions (including temporary `activeTab` grants).
    pub fn authorize_imperative_injection(
        &self,
        ext_id: &ExtensionId,
        frame: &FrameNavigationContext,
        files: &[String],
        world: ExecutionWorld,
        registry: &ExtensionRegistry,
    ) -> Mv3Result<InjectionEntry> {
        let ext = registry
            .get(ext_id)
            .ok_or_else(|| Mv3Error::ExtensionNotFound(ext_id.to_string()))?;
        if !ext.is_enabled() {
            return Err(Mv3Error::ExtensionDisabled(ext_id.to_string()));
        }
        if !ext.has_permission(&Permission::Scripting) {
            return Err(Mv3Error::PermissionDenied(format!(
                "extension '{ext_id}' lacks 'scripting' permission"
            )));
        }
        if files.is_empty() {
            return Err(Mv3Error::ContentScriptError(
                "executeScript requires at least one script file".to_string(),
            ));
        }
        for f in files {
            validate_extension_relative_path(f)?;
        }
        let target_url = ParsedExtensionUrl::parse(&frame.url)?;
        if matches!(
            target_url.scheme.as_str(),
            "chrome" | "chrome-extension" | "devtools"
        ) {
            return Err(Mv3Error::PermissionDenied(format!(
                "cannot inject scripts into privileged URL '{}'",
                frame.url
            )));
        }
        if !ext.can_access_url(&target_url, Some(frame.tab_id)) {
            return Err(Mv3Error::PermissionDenied(format!(
                "extension '{ext_id}' lacks host permission or activeTab grant for '{}'",
                frame.url
            )));
        }
        Ok(InjectionEntry {
            extension_id: ext_id.clone(),
            dynamic_script_id: None,
            css_files: Vec::new(),
            js_files: files.to_vec(),
            run_at: RunAt::DocumentIdle,
            world,
        })
    }
}

fn content_script_matches_frame(
    spec: &ContentScriptSpec,
    frame: &FrameNavigationContext,
    parsed_frame_url: Option<&ParsedExtensionUrl>,
    parsed_precursor: Option<&ParsedExtensionUrl>,
    ext: &InstalledExtension,
    require_host_permission: bool,
) -> bool {
    // Respect `all_frames`
    if !frame.is_main_frame && !spec.all_frames {
        return false;
    }

    // Determine effective URL for pattern matching
    let effective_url: &ParsedExtensionUrl = if frame.is_opaque_fallback_scheme() {
        let fallback_allowed = spec.match_origin_as_fallback
            || (frame.is_about_blank_or_srcdoc() && spec.match_about_blank);
        if !fallback_allowed {
            return false;
        }
        let Some(precursor) = parsed_precursor else {
            return false;
        };
        precursor
    } else {
        let Some(u) = parsed_frame_url else {
            return false;
        };
        u
    };

    // Never inject into privileged browser internal schemes
    if matches!(
        effective_url.scheme.as_str(),
        "chrome" | "chrome-extension" | "devtools"
    ) {
        return false;
    }

    // Check user-withheld host restrictions always; dynamic scripts also require host permission
    if ext
        .host_permissions
        .withheld_patterns()
        .iter()
        .any(|w| w.matches_url(effective_url))
    {
        return false;
    }
    if require_host_permission && !ext.can_access_url(effective_url, Some(frame.tab_id)) {
        return false;
    }

    // `matches` must match at least one pattern
    if !spec.matches.iter().any(|m| m.matches_url(effective_url)) {
        return false;
    }

    // `exclude_matches` overrides `matches`
    if spec
        .exclude_matches
        .iter()
        .any(|ex| ex.matches_url(effective_url))
    {
        return false;
    }

    // `include_globs` (if non-empty, at least one must match the full URL string)
    if !spec.include_globs.is_empty()
        && !spec
            .include_globs
            .iter()
            .any(|g| wildcard_match(g, &effective_url.raw, true))
    {
        return false;
    }

    // `exclude_globs` overrides `include_globs`
    if spec
        .exclude_globs
        .iter()
        .any(|g| wildcard_match(g, &effective_url.raw, true))
    {
        return false;
    }

    true
}

// ----------------------------------------------------------------------------
// Isolated-World Security Guard
// ----------------------------------------------------------------------------

/// Identifies the JavaScript execution context attempting an operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionContextKind {
    /// Page's `MAIN` JS world (untrusted web page or `world: "MAIN"` content script).
    PageMainWorld { tab_id: u64, frame_id: u64, url: String },
    /// Content script's `ISOLATED` V8 world scoped to `extension_id`.
    ContentScriptIsolatedWorld {
        extension_id: ExtensionId,
        tab_id: u64,
        frame_id: u64,
        url: String,
    },
    /// Trusted extension page (`chrome-extension://<id>/popup.html`, options, offscreen).
    ExtensionPage {
        extension_id: ExtensionId,
        tab_id: Option<u64>,
    },
    /// Trusted MV3 background service worker for `extension_id`.
    ServiceWorker { extension_id: ExtensionId },
}

/// Extension API surface targeted by a script context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionApiTarget {
    /// `chrome.runtime.sendMessage` / `connect` / `getURL` / `id`.
    RuntimeMessaging,
    /// `chrome.storage.{local, sync, managed}`.
    StoragePersistent,
    /// `chrome.storage.session` (governed by `StorageAccessLevel`).
    StorageSession,
    /// `chrome.i18n.*`.
    I18n,
    /// Privileged extension-only APIs (`tabs`, `cookies`, `declarativeNetRequest`, `scripting`, etc.).
    PrivilegedApi(Permission),
}

/// Specific isolated-world boundary action being audited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IsolatedWorldAccessKind {
    /// Reading or mutating shared DOM nodes (allowed for both Main & Isolated worlds).
    DomAccess,
    /// Reading/writing JavaScript global properties or object expandos in another world.
    ReadCrossWorldJsGlobal { target_world: ExecutionWorld },
    /// Calling a `chrome.*` extension API.
    CallExtensionApi(ExtensionApiTarget),
    /// Accessing another extension's isolated world or storage.
    CrossExtensionAccess { target_extension: ExtensionId },
    /// Loading an extension resource (`chrome-extension://<target>/<path>`).
    FetchExtensionResource {
        target_extension: ExtensionId,
        resource_path: String,
    },
}

/// Decision returned by `IsolatedWorldGuard::check_access`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IsolatedWorldDecision {
    Allowed,
    Denied(String),
}

impl IsolatedWorldDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }
}

/// Security audit record emitted whenever an isolated-world boundary violation occurs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityAuditEvent {
    pub context: ExecutionContextKind,
    pub action: IsolatedWorldAccessKind,
    pub reason: String,
}

/// Enforces Chrome's V8 Isolated World security invariants between web pages
/// (`ExecutionWorld::Main`), content scripts (`ExecutionWorld::Isolated`),
/// and privileged extension contexts (`ExtensionPage` / `ServiceWorker`).
#[derive(Debug, Default)]
pub struct IsolatedWorldGuard {
    audit_log: VecDeque<SecurityAuditEvent>,
    max_audit_entries: usize,
}

impl IsolatedWorldGuard {
    /// Creates a new `IsolatedWorldGuard` with a bounded security audit ring buffer.
    pub fn new() -> Self {
        Self {
            audit_log: VecDeque::new(),
            max_audit_entries: 1024,
        }
    }

    /// Evaluates whether `context` is allowed to perform `action` under MV3
    /// isolated-world and permission sandboxing rules.
    pub fn check_access(
        &mut self,
        context: &ExecutionContextKind,
        action: &IsolatedWorldAccessKind,
        registry: &ExtensionRegistry,
        session_storage_untrusted_allowed: bool,
    ) -> IsolatedWorldDecision {
        let decision =
            self.evaluate_inner(context, action, registry, session_storage_untrusted_allowed);
        if let IsolatedWorldDecision::Denied(ref reason) = decision {
            if self.audit_log.len() >= self.max_audit_entries {
                self.audit_log.pop_front();
            }
            self.audit_log.push_back(SecurityAuditEvent {
                context: context.clone(),
                action: action.clone(),
                reason: reason.clone(),
            });
        }
        decision
    }

    fn evaluate_inner(
        &self,
        context: &ExecutionContextKind,
        action: &IsolatedWorldAccessKind,
        registry: &ExtensionRegistry,
        session_storage_untrusted_allowed: bool,
    ) -> IsolatedWorldDecision {
        match action {
            IsolatedWorldAccessKind::DomAccess => match context {
                ExecutionContextKind::PageMainWorld { .. }
                | ExecutionContextKind::ContentScriptIsolatedWorld { .. }
                | ExecutionContextKind::ExtensionPage { .. } => IsolatedWorldDecision::Allowed,
                ExecutionContextKind::ServiceWorker { .. } => IsolatedWorldDecision::Denied(
                    "MV3 background service workers have no DOM access; use an offscreen document"
                        .to_string(),
                ),
            },

            IsolatedWorldAccessKind::ReadCrossWorldJsGlobal { target_world } => match context {
                ExecutionContextKind::PageMainWorld { .. } => match target_world {
                    ExecutionWorld::Main => IsolatedWorldDecision::Allowed,
                    ExecutionWorld::Isolated => IsolatedWorldDecision::Denied(
                        "MAIN world cannot read or tamper with ISOLATED content-script JS globals"
                            .to_string(),
                    ),
                },
                ExecutionContextKind::ContentScriptIsolatedWorld { .. } => match target_world {
                    ExecutionWorld::Isolated => IsolatedWorldDecision::Allowed,
                    ExecutionWorld::Main => IsolatedWorldDecision::Denied(
                        "ISOLATED content script cannot directly read MAIN world JS expandos; use window.postMessage"
                            .to_string(),
                    ),
                },
                ExecutionContextKind::ExtensionPage { .. }
                | ExecutionContextKind::ServiceWorker { .. } => IsolatedWorldDecision::Denied(
                    "extension background/page contexts cannot access web page JS worlds directly"
                        .to_string(),
                ),
            },

            IsolatedWorldAccessKind::CallExtensionApi(api) => match context {
                ExecutionContextKind::PageMainWorld { .. } => IsolatedWorldDecision::Denied(
                    "MAIN world has zero access to chrome.* extension APIs".to_string(),
                ),
                ExecutionContextKind::ContentScriptIsolatedWorld { extension_id, .. } => {
                    let Some(ext) = registry.get(extension_id) else {
                        return IsolatedWorldDecision::Denied(format!(
                            "unknown extension '{extension_id}'"
                        ));
                    };
                    if !ext.is_enabled() {
                        return IsolatedWorldDecision::Denied(format!(
                            "extension '{extension_id}' is disabled"
                        ));
                    }
                    match api {
                        ExtensionApiTarget::RuntimeMessaging | ExtensionApiTarget::I18n => {
                            IsolatedWorldDecision::Allowed
                        }
                        ExtensionApiTarget::StoragePersistent => {
                            if ext.has_permission(&Permission::Storage) {
                                IsolatedWorldDecision::Allowed
                            } else {
                                IsolatedWorldDecision::Denied(
                                    "content script lacks 'storage' permission".to_string(),
                                )
                            }
                        }
                        ExtensionApiTarget::StorageSession => {
                            if !ext.has_permission(&Permission::Storage) {
                                IsolatedWorldDecision::Denied(
                                    "content script lacks 'storage' permission".to_string(),
                                )
                            } else if !session_storage_untrusted_allowed {
                                IsolatedWorldDecision::Denied(
                                    "chrome.storage.session is restricted to TRUSTED_CONTEXTS"
                                        .to_string(),
                                )
                            } else {
                                IsolatedWorldDecision::Allowed
                            }
                        }
                        ExtensionApiTarget::PrivilegedApi(perm) => IsolatedWorldDecision::Denied(
                            format!(
                                "content script isolated world cannot directly call privileged API '{}' — relay via runtime.sendMessage to service worker",
                                perm.as_str()
                            ),
                        ),
                    }
                }
                ExecutionContextKind::ExtensionPage { extension_id, .. }
                | ExecutionContextKind::ServiceWorker { extension_id } => {
                    let Some(ext) = registry.get(extension_id) else {
                        return IsolatedWorldDecision::Denied(format!(
                            "unknown extension '{extension_id}'"
                        ));
                    };
                    if !ext.is_enabled() {
                        return IsolatedWorldDecision::Denied(format!(
                            "extension '{extension_id}' is disabled"
                        ));
                    }
                    match api {
                        ExtensionApiTarget::RuntimeMessaging | ExtensionApiTarget::I18n => {
                            IsolatedWorldDecision::Allowed
                        }
                        ExtensionApiTarget::StoragePersistent
                        | ExtensionApiTarget::StorageSession => {
                            if ext.has_permission(&Permission::Storage) {
                                IsolatedWorldDecision::Allowed
                            } else {
                                IsolatedWorldDecision::Denied(format!(
                                    "extension '{extension_id}' lacks 'storage' permission"
                                ))
                            }
                        }
                        ExtensionApiTarget::PrivilegedApi(perm) => {
                            if ext.has_permission(perm) {
                                IsolatedWorldDecision::Allowed
                            } else {
                                IsolatedWorldDecision::Denied(format!(
                                    "extension '{extension_id}' lacks '{}' permission",
                                    perm.as_str()
                                ))
                            }
                        }
                    }
                }
            },

            IsolatedWorldAccessKind::CrossExtensionAccess { target_extension } => {
                let caller_ext = match context {
                    ExecutionContextKind::ContentScriptIsolatedWorld { extension_id, .. }
                    | ExecutionContextKind::ExtensionPage { extension_id, .. }
                    | ExecutionContextKind::ServiceWorker { extension_id } => Some(extension_id),
                    ExecutionContextKind::PageMainWorld { .. } => None,
                };
                if caller_ext == Some(target_extension) {
                    IsolatedWorldDecision::Allowed
                } else {
                    IsolatedWorldDecision::Denied(format!(
                        "cross-extension isolated-world access to '{target_extension}' is strictly forbidden"
                    ))
                }
            }

            IsolatedWorldAccessKind::FetchExtensionResource {
                target_extension,
                resource_path,
            } => {
                let Some(target_ext) = registry.get(target_extension) else {
                    return IsolatedWorldDecision::Denied(format!(
                        "target extension '{target_extension}' not found"
                    ));
                };
                let (req_url, req_ext) = match context {
                    ExecutionContextKind::PageMainWorld { url, .. } => {
                        (ParsedExtensionUrl::parse(url).ok(), None)
                    }
                    ExecutionContextKind::ContentScriptIsolatedWorld {
                        extension_id, url, ..
                    } => (ParsedExtensionUrl::parse(url).ok(), Some(extension_id)),
                    ExecutionContextKind::ExtensionPage { extension_id, .. }
                    | ExecutionContextKind::ServiceWorker { extension_id } => {
                        (None, Some(extension_id))
                    }
                };
                if target_ext.is_web_accessible_resource(
                    resource_path,
                    req_url.as_ref(),
                    req_ext,
                ) {
                    IsolatedWorldDecision::Allowed
                } else {
                    IsolatedWorldDecision::Denied(format!(
                        "resource '{resource_path}' of extension '{target_extension}' is not listed in web_accessible_resources for this requester"
                    ))
                }
            }
        }
    }

    /// Returns a slice-compatible view of recorded security audit violations.
    pub fn audit_log(&self) -> &VecDeque<SecurityAuditEvent> {
        &self.audit_log
    }

    /// Drains all recorded security audit events.
    pub fn drain_audit_log(&mut self) -> Vec<SecurityAuditEvent> {
        self.audit_log.drain(..).collect()
    }
}

// ============================================================================
// Section 13: Extension Message Bus (`sendMessage` & Long-Lived `MessagePort`)
// ============================================================================

/// Default Chrome structured-clone IPC message payload byte cap (64 MiB).
pub const DEFAULT_MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// Unique identifier for a long-lived `MessagePort` channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PortId(pub u64);

/// Addressable endpoint on the extension message bus.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MessageEndpoint {
    ServiceWorker {
        extension_id: ExtensionId,
    },
    ExtensionPage {
        extension_id: ExtensionId,
        tab_id: u64,
        frame_id: u64,
        url: String,
    },
    ContentScript {
        extension_id: ExtensionId,
        tab_id: u64,
        frame_id: u64,
        url: String,
    },
    WebPage {
        tab_id: u64,
        frame_id: u64,
        url: String,
    },
}

impl MessageEndpoint {
    /// Returns the owning `ExtensionId`, if this is an extension endpoint.
    pub fn extension_id(&self) -> Option<&ExtensionId> {
        match self {
            Self::ServiceWorker { extension_id }
            | Self::ExtensionPage { extension_id, .. }
            | Self::ContentScript { extension_id, .. } => Some(extension_id),
            Self::WebPage { .. } => None,
        }
    }

    /// Returns `(tab_id, frame_id)` if this endpoint lives inside a tab/frame.
    pub fn tab_and_frame(&self) -> Option<(u64, u64)> {
        match self {
            Self::ExtensionPage {
                tab_id, frame_id, ..
            }
            | Self::ContentScript {
                tab_id, frame_id, ..
            }
            | Self::WebPage {
                tab_id, frame_id, ..
            } => Some((*tab_id, *frame_id)),
            Self::ServiceWorker { .. } => None,
        }
    }

    /// Returns the URL of the endpoint (or `chrome-extension://<id>/sw` for a service worker).
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::ExtensionPage { url, .. }
            | Self::ContentScript { url, .. }
            | Self::WebPage { url, .. } => Some(url.as_str()),
            Self::ServiceWorker { .. } => None,
        }
    }
}

/// Sender metadata attached to every delivered message or `Port` (`chrome.runtime.MessageSender`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSender {
    pub extension_id: Option<ExtensionId>,
    pub tab_id: Option<u64>,
    pub frame_id: Option<u64>,
    pub url: Option<String>,
    pub origin: Option<String>,
}

impl MessageSender {
    /// Constructs a `MessageSender` from a `MessageEndpoint`.
    pub fn from_endpoint(endpoint: &MessageEndpoint) -> Self {
        let origin = endpoint
            .url()
            .and_then(|u| ParsedExtensionUrl::parse(u).ok())
            .map(|p| p.origin())
            .or_else(|| endpoint.extension_id().map(ExtensionId::origin));
        let (tab_id, frame_id) = match endpoint.tab_and_frame() {
            Some((t, f)) => (Some(t), Some(f)),
            None => (None, None),
        };
        Self {
            extension_id: endpoint.extension_id().cloned(),
            tab_id,
            frame_id,
            url: endpoint.url().map(ToString::to_string),
            origin,
        }
    }
}

/// A one-shot message delivered via `chrome.runtime.sendMessage` or `chrome.tabs.sendMessage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneShotMessage {
    pub message_id: u64,
    pub sender: MessageSender,
    pub target: MessageEndpoint,
    pub payload: Mv3Value,
    pub sent_at_ms: u64,
}

/// Response status for a one-shot `sendMessage` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OneShotResponse {
    Pending,
    Resolved(Mv3Value),
    /// Peer closed or listener did not call `sendResponse`.
    ChannelClosed(String),
}

/// Lifecycle state of a long-lived `MessagePort`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortState {
    Connected,
    Disconnected,
}

/// Reason why a `MessagePort` disconnected (`onDisconnect`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortDisconnectReason {
    /// Peer called `port.disconnect()`.
    ExplicitDisconnect,
    /// Peer's frame navigated away or was destroyed.
    FrameNavigated { tab_id: u64, frame_id: u64 },
    /// Peer's tab was closed.
    TabClosed { tab_id: u64 },
    /// Extension was disabled, reloaded, or uninstalled.
    ExtensionTerminated(ExtensionId),
    /// Target endpoint did not exist or rejected connection.
    ReceivingEndDoesNotExist,
}

/// A long-lived bidirectional `chrome.runtime.Port` channel between two endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagePort {
    pub id: PortId,
    pub name: String,
    pub initiator: MessageEndpoint,
    pub receiver: MessageEndpoint,
    pub sender: MessageSender,
    pub state: PortState,
    pub disconnect_reason: Option<PortDisconnectReason>,
    pub messages_sent: u64,
}

/// Event delivered to an endpoint's mailbox from the `ExtensionMessageBus`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortEvent {
    /// Target endpoint received a new incoming `onConnect` / `onConnectExternal` port.
    Connected {
        port_id: PortId,
        name: String,
        sender: MessageSender,
    },
    /// Message arrived on an open `MessagePort` (`port.onMessage`).
    Message {
        port_id: PortId,
        from: MessageEndpoint,
        payload: Mv3Value,
    },
    /// Peer disconnected (`port.onDisconnect`).
    Disconnected {
        port_id: PortId,
        reason: PortDisconnectReason,
    },
}

/// Routes one-shot `sendMessage` RPCs and long-lived `MessagePort` channels
/// across service workers, extension pages, content scripts, and externally
/// connectable web pages, enforcing `externally_connectable` and payload limits.
#[derive(Debug)]
pub struct ExtensionMessageBus {
    max_message_bytes: usize,
    next_message_id: u64,
    next_port_id: u64,
    one_shot_inboxes: BTreeMap<MessageEndpoint, VecDeque<OneShotMessage>>,
    one_shot_responses: BTreeMap<u64, OneShotResponse>,
    ports: BTreeMap<PortId, MessagePort>,
    port_events: BTreeMap<MessageEndpoint, VecDeque<PortEvent>>,
}

impl Default for ExtensionMessageBus {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_MESSAGE_BYTES)
    }
}

impl ExtensionMessageBus {
    /// Creates a new `ExtensionMessageBus` with the given max payload byte limit.
    pub fn new(max_message_bytes: usize) -> Self {
        Self {
            max_message_bytes,
            next_message_id: 1,
            next_port_id: 1,
            one_shot_inboxes: BTreeMap::new(),
            one_shot_responses: BTreeMap::new(),
            ports: BTreeMap::new(),
            port_events: BTreeMap::new(),
        }
    }

    /// Sends a one-shot message (`chrome.runtime.sendMessage` / `chrome.tabs.sendMessage`).
    /// Returns the assigned `message_id` for tracking `sendResponse`.
    pub fn send_message(
        &mut self,
        from: MessageEndpoint,
        to: MessageEndpoint,
        payload: Mv3Value,
        now_ms: u64,
        registry: &mut ExtensionRegistry,
    ) -> Mv3Result<u64> {
        self.validate_payload(&payload)?;
        validate_message_route(&from, &to, registry)?;

        let msg_id = self.next_message_id;
        self.next_message_id = self.next_message_id.saturating_add(1);

        // Wake target service worker if messaging an extension's SW
        if let MessageEndpoint::ServiceWorker { ref extension_id } = to {
            registry.wake_service_worker(
                extension_id,
                ServiceWorkerWakeReason::MessageReceived,
                now_ms,
            );
        }

        let msg = OneShotMessage {
            message_id: msg_id,
            sender: MessageSender::from_endpoint(&from),
            target: to.clone(),
            payload,
            sent_at_ms: now_ms,
        };
        self.one_shot_inboxes
            .entry(to)
            .or_default()
            .push_back(msg);
        self.one_shot_responses
            .insert(msg_id, OneShotResponse::Pending);
        Ok(msg_id)
    }

    /// Drains all queued one-shot messages for `endpoint`.
    pub fn drain_one_shot_messages(&mut self, endpoint: &MessageEndpoint) -> Vec<OneShotMessage> {
        self.one_shot_inboxes
            .get_mut(endpoint)
            .map(|q| q.drain(..).collect())
            .unwrap_or_default()
    }

    /// Resolves a pending one-shot message (`sendResponse(response)`).
    pub fn respond_to_message(&mut self, message_id: u64, response: Mv3Value) -> Mv3Result<()> {
        self.validate_payload(&response)?;
        let entry = self
            .one_shot_responses
            .get_mut(&message_id)
            .ok_or_else(|| {
                Mv3Error::MessageError(format!("one-shot message {message_id} not found"))
            })?;
        match entry {
            OneShotResponse::Pending => {
                *entry = OneShotResponse::Resolved(response);
                Ok(())
            }
            _ => Err(Mv3Error::MessageError(format!(
                "one-shot message {message_id} already resolved or closed"
            ))),
        }
    }

    /// Closes a pending one-shot message channel without sending a response.
    pub fn close_one_shot_channel(&mut self, message_id: u64, reason: impl Into<String>) {
        if let Some(entry) = self.one_shot_responses.get_mut(&message_id)
            && matches!(entry, OneShotResponse::Pending) {
                *entry = OneShotResponse::ChannelClosed(reason.into());
            }
    }

    /// Inspects the response state of a one-shot message.
    pub fn get_one_shot_response(&self, message_id: u64) -> Option<&OneShotResponse> {
        self.one_shot_responses.get(&message_id)
    }

    /// Opens a long-lived `MessagePort` (`chrome.runtime.connect` / `chrome.tabs.connect`).
    /// Acquires a service worker keepalive if either endpoint is a `ServiceWorker`.
    pub fn connect(
        &mut self,
        from: MessageEndpoint,
        to: MessageEndpoint,
        port_name: impl Into<String>,
        now_ms: u64,
        registry: &mut ExtensionRegistry,
    ) -> Mv3Result<PortId> {
        validate_message_route(&from, &to, registry)?;

        let port_id = PortId(self.next_port_id);
        self.next_port_id = self.next_port_id.saturating_add(1);
        let name = port_name.into();
        let sender = MessageSender::from_endpoint(&from);

        // Wake & keepalive any ServiceWorker endpoint involved in the port
        for ep in [&from, &to] {
            if let MessageEndpoint::ServiceWorker { extension_id } = ep {
                registry.wake_service_worker(
                    extension_id,
                    ServiceWorkerWakeReason::PortConnected(port_id.0),
                    now_ms,
                );
                if let Some(ext) = registry.get_mut(extension_id)
                    && let Some(ref mut sw) = ext.service_worker {
                        sw.acquire_keepalive(now_ms);
                    }
            }
        }

        let port = MessagePort {
            id: port_id,
            name: name.clone(),
            initiator: from,
            receiver: to.clone(),
            sender: sender.clone(),
            state: PortState::Connected,
            disconnect_reason: None,
            messages_sent: 0,
        };
        self.ports.insert(port_id, port);

        self.port_events
            .entry(to)
            .or_default()
            .push_back(PortEvent::Connected {
                port_id,
                name,
                sender,
            });

        Ok(port_id)
    }

    /// Posts a message on an open `MessagePort` (`port.postMessage(payload)`).
    pub fn post_message(
        &mut self,
        port_id: PortId,
        from: &MessageEndpoint,
        payload: Mv3Value,
    ) -> Mv3Result<()> {
        self.validate_payload(&payload)?;
        let port = self
            .ports
            .get_mut(&port_id)
            .ok_or(Mv3Error::PortNotFound(port_id.0))?;
        if port.state != PortState::Connected {
            return Err(Mv3Error::PortDisconnected(port_id.0));
        }

        let target = if from == &port.initiator {
            port.receiver.clone()
        } else if from == &port.receiver {
            port.initiator.clone()
        } else {
            return Err(Mv3Error::MessageError(format!(
                "endpoint is not a participant of port {}",
                port_id.0
            )));
        };

        port.messages_sent = port.messages_sent.saturating_add(1);
        self.port_events
            .entry(target)
            .or_default()
            .push_back(PortEvent::Message {
                port_id,
                from: from.clone(),
                payload,
            });
        Ok(())
    }

    /// Disconnects a `MessagePort` explicitly (`port.disconnect()`), firing `onDisconnect`
    /// on the peer endpoint and releasing any ServiceWorker keepalive.
    pub fn disconnect_port(
        &mut self,
        port_id: PortId,
        initiator_of_disconnect: Option<&MessageEndpoint>,
        reason: PortDisconnectReason,
        now_ms: u64,
        registry: &mut ExtensionRegistry,
    ) -> Mv3Result<()> {
        let port = self
            .ports
            .get_mut(&port_id)
            .ok_or(Mv3Error::PortNotFound(port_id.0))?;
        if port.state == PortState::Disconnected {
            return Ok(());
        }

        port.state = PortState::Disconnected;
        port.disconnect_reason = Some(reason.clone());

        let initiator_ep = port.initiator.clone();
        let receiver_ep = port.receiver.clone();

        // Release service worker keepalives
        for ep in [&initiator_ep, &receiver_ep] {
            if let MessageEndpoint::ServiceWorker { extension_id } = ep
                && let Some(ext) = registry.get_mut(extension_id)
                    && let Some(ref mut sw) = ext.service_worker {
                        sw.release_keepalive(now_ms);
                    }
        }

        // Notify peer(s) with `onDisconnect`
        if let Some(caller) = initiator_of_disconnect {
            let peer = if caller == &initiator_ep {
                Some(receiver_ep)
            } else if caller == &receiver_ep {
                Some(initiator_ep)
            } else {
                None
            };
            if let Some(p) = peer {
                self.port_events
                    .entry(p)
                    .or_default()
                    .push_back(PortEvent::Disconnected { port_id, reason });
            }
        } else {
            for ep in [initiator_ep, receiver_ep] {
                self.port_events
                    .entry(ep)
                    .or_default()
                    .push_back(PortEvent::Disconnected {
                        port_id,
                        reason: reason.clone(),
                    });
            }
        }

        Ok(())
    }

    /// Disconnects all ports attached to `(tab_id, frame_id)` (e.g. on navigation),
    /// firing `onDisconnect` on surviving peer endpoints. Returns count disconnected.
    pub fn disconnect_frame(
        &mut self,
        tab_id: u64,
        frame_id: u64,
        now_ms: u64,
        registry: &mut ExtensionRegistry,
    ) -> usize {
        let affected: Vec<(PortId, MessageEndpoint)> = self
            .ports
            .iter()
            .filter(|(_, p)| p.state == PortState::Connected)
            .filter_map(|(&pid, p)| {
                if p.initiator.tab_and_frame() == Some((tab_id, frame_id)) {
                    Some((pid, p.initiator.clone()))
                } else if p.receiver.tab_and_frame() == Some((tab_id, frame_id)) {
                    Some((pid, p.receiver.clone()))
                } else {
                    None
                }
            })
            .collect();

        let count = affected.len();
        for (pid, gone_ep) in affected {
            let _ = self.disconnect_port(
                pid,
                Some(&gone_ep),
                PortDisconnectReason::FrameNavigated { tab_id, frame_id },
                now_ms,
                registry,
            );
        }
        count
    }

    /// Disconnects all ports attached to `tab_id` (e.g. when a tab closes).
    pub fn disconnect_tab(
        &mut self,
        tab_id: u64,
        now_ms: u64,
        registry: &mut ExtensionRegistry,
    ) -> usize {
        let affected: Vec<(PortId, MessageEndpoint)> = self
            .ports
            .iter()
            .filter(|(_, p)| p.state == PortState::Connected)
            .filter_map(|(&pid, p)| {
                if p.initiator.tab_and_frame().is_some_and(|(t, _)| t == tab_id) {
                    Some((pid, p.initiator.clone()))
                } else if p.receiver.tab_and_frame().is_some_and(|(t, _)| t == tab_id) {
                    Some((pid, p.receiver.clone()))
                } else {
                    None
                }
            })
            .collect();

        let count = affected.len();
        for (pid, gone_ep) in affected {
            let _ = self.disconnect_port(
                pid,
                Some(&gone_ep),
                PortDisconnectReason::TabClosed { tab_id },
                now_ms,
                registry,
            );
        }
        count
    }

    /// Disconnects all ports owned by or connected to `ext_id` (disable/uninstall).
    pub fn disconnect_extension(
        &mut self,
        ext_id: &ExtensionId,
        now_ms: u64,
        registry: &mut ExtensionRegistry,
    ) -> usize {
        let affected: Vec<PortId> = self
            .ports
            .iter()
            .filter(|(_, p)| {
                p.state == PortState::Connected
                    && (p.initiator.extension_id() == Some(ext_id)
                        || p.receiver.extension_id() == Some(ext_id))
            })
            .map(|(&pid, _)| pid)
            .collect();

        let count = affected.len();
        for pid in affected {
            let _ = self.disconnect_port(
                pid,
                None,
                PortDisconnectReason::ExtensionTerminated(ext_id.clone()),
                now_ms,
                registry,
            );
        }
        count
    }

    /// Drains all queued `PortEvent`s (`Connected`, `Message`, `Disconnected`) for `endpoint`.
    pub fn drain_port_events(&mut self, endpoint: &MessageEndpoint) -> Vec<PortEvent> {
        self.port_events
            .get_mut(endpoint)
            .map(|q| q.drain(..).collect())
            .unwrap_or_default()
    }

    /// Looks up a `MessagePort` by `PortId`.
    pub fn get_port(&self, port_id: PortId) -> Option<&MessagePort> {
        self.ports.get(&port_id)
    }

    /// Counts currently open `MessagePort`s involving `ext_id`.
    pub fn active_port_count(&self, ext_id: &ExtensionId) -> usize {
        self.ports
            .values()
            .filter(|p| {
                p.state == PortState::Connected
                    && (p.initiator.extension_id() == Some(ext_id)
                        || p.receiver.extension_id() == Some(ext_id))
            })
            .count()
    }

    fn validate_payload(&self, payload: &Mv3Value) -> Mv3Result<()> {
        payload.validate_structured_clone()?;
        let bytes = payload.json_byte_len();
        if bytes > self.max_message_bytes {
            return Err(Mv3Error::QuotaExceeded {
                resource: "message_payload_bytes".to_string(),
                limit: self.max_message_bytes,
                attempted: bytes,
            });
        }
        Ok(())
    }
}

fn validate_message_route(
    from: &MessageEndpoint,
    to: &MessageEndpoint,
    registry: &ExtensionRegistry,
) -> Mv3Result<()> {
    // Target must be an extension endpoint (web pages cannot be directly targeted by runtime.sendMessage)
    let target_ext_id = to.extension_id().ok_or_else(|| {
        Mv3Error::MessageError(
            "target endpoint must belong to an installed extension (use window.postMessage for web pages)"
                .to_string(),
        )
    })?;
    let target_ext = registry
        .get(target_ext_id)
        .ok_or_else(|| Mv3Error::ExtensionNotFound(target_ext_id.to_string()))?;
    if !target_ext.is_enabled() {
        return Err(Mv3Error::ExtensionDisabled(target_ext_id.to_string()));
    }

    // Same-extension messaging is always permitted
    if from.extension_id() == Some(target_ext_id) {
        return Ok(());
    }

    // Cross-extension or WebPage -> Extension messaging requires `externally_connectable`
    match from {
        MessageEndpoint::WebPage { url, .. } => {
            let parsed = ParsedExtensionUrl::parse(url)?;
            if target_ext.allows_external_connection(Some(&parsed), None) {
                Ok(())
            } else {
                Err(Mv3Error::PermissionDenied(format!(
                    "web page '{url}' is not permitted by externally_connectable of extension '{target_ext_id}'"
                )))
            }
        }
        MessageEndpoint::ServiceWorker { extension_id }
        | MessageEndpoint::ExtensionPage { extension_id, .. }
        | MessageEndpoint::ContentScript { extension_id, .. } => {
            let sender_ext = registry
                .get(extension_id)
                .ok_or_else(|| Mv3Error::ExtensionNotFound(extension_id.to_string()))?;
            if !sender_ext.is_enabled() {
                return Err(Mv3Error::ExtensionDisabled(extension_id.to_string()));
            }
            if target_ext.allows_external_connection(None, Some(extension_id)) {
                Ok(())
            } else {
                Err(Mv3Error::PermissionDenied(format!(
                    "extension '{extension_id}' is not permitted by externally_connectable of extension '{target_ext_id}'"
                )))
            }
        }
    }
}

// ============================================================================
// Section 14: `chrome.storage` Areas, Chrome Quotas, `onChanged` & Persistence
// ============================================================================

/// Chrome `storage.local` default quota: 10 MiB (Chrome 114+).
pub const STORAGE_LOCAL_QUOTA_BYTES: usize = 10 * 1024 * 1024;
/// Chrome `storage.sync` total quota: 100 KiB (`102_400` bytes).
pub const STORAGE_SYNC_QUOTA_BYTES: usize = 102_400;
/// Chrome `storage.sync` per-item quota: 8 KiB (`8_192` bytes).
pub const STORAGE_SYNC_QUOTA_BYTES_PER_ITEM: usize = 8_192;
/// Chrome `storage.sync` maximum item count: 512.
pub const STORAGE_SYNC_MAX_ITEMS: usize = 512;
/// Chrome `storage.sync` maximum write operations per minute: 120.
pub const STORAGE_SYNC_MAX_WRITES_PER_MINUTE: usize = 120;
/// Chrome `storage.sync` maximum write operations per hour: 1800.
pub const STORAGE_SYNC_MAX_WRITES_PER_HOUR: usize = 1_800;
/// Chrome `storage.session` default quota: 10 MiB.
pub const STORAGE_SESSION_QUOTA_BYTES: usize = 10 * 1024 * 1024;

/// Binary snapshot magic header (`NMV3`).
const STORAGE_SNAPSHOT_MAGIC: [u8; 4] = *b"NMV3";
const STORAGE_SNAPSHOT_VERSION: u16 = 1;

/// Which `chrome.storage` area is targeted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StorageAreaKind {
    Local,
    Sync,
    Session,
    Managed,
}

impl StorageAreaKind {
    /// Returns Chrome's canonical area name (`"local"`, `"sync"`, `"session"`, `"managed"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Sync => "sync",
            Self::Session => "session",
            Self::Managed => "managed",
        }
    }

    fn tag(self) -> u8 {
        match self {
            Self::Local => 1,
            Self::Sync => 2,
            Self::Session => 3,
            Self::Managed => 4,
        }
    }

    fn from_tag(tag: u8) -> Mv3Result<Self> {
        match tag {
            1 => Ok(Self::Local),
            2 => Ok(Self::Sync),
            3 => Ok(Self::Session),
            4 => Ok(Self::Managed),
            _ => Err(Mv3Error::SerializationError(format!(
                "unknown storage area tag {tag}"
            ))),
        }
    }
}

/// Access level for `chrome.storage.session` (`chrome.storage.AccessLevel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[derive(Default)]
pub enum StorageAccessLevel {
    /// Only trusted extension contexts (service worker, popup, options) may access.
    #[default]
    TrustedContexts,
    /// Both trusted extension contexts and untrusted content scripts may access.
    TrustedAndUntrustedContexts,
}


/// Quota limits for a single `ExtensionStorageArea`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageQuotaConfig {
    pub quota_bytes: Option<usize>,
    pub quota_bytes_per_item: Option<usize>,
    pub max_items: Option<usize>,
    pub max_writes_per_minute: Option<usize>,
    pub max_writes_per_hour: Option<usize>,
}

impl StorageQuotaConfig {
    /// Returns authentic Chrome MV3 default quotas for `kind`.
    pub fn for_area(kind: StorageAreaKind, unlimited_storage: bool) -> Self {
        match kind {
            StorageAreaKind::Local => Self {
                quota_bytes: if unlimited_storage {
                    None
                } else {
                    Some(STORAGE_LOCAL_QUOTA_BYTES)
                },
                quota_bytes_per_item: None,
                max_items: None,
                max_writes_per_minute: None,
                max_writes_per_hour: None,
            },
            StorageAreaKind::Sync => Self {
                quota_bytes: Some(STORAGE_SYNC_QUOTA_BYTES),
                quota_bytes_per_item: Some(STORAGE_SYNC_QUOTA_BYTES_PER_ITEM),
                max_items: Some(STORAGE_SYNC_MAX_ITEMS),
                max_writes_per_minute: Some(STORAGE_SYNC_MAX_WRITES_PER_MINUTE),
                max_writes_per_hour: Some(STORAGE_SYNC_MAX_WRITES_PER_HOUR),
            },
            StorageAreaKind::Session => Self {
                quota_bytes: Some(STORAGE_SESSION_QUOTA_BYTES),
                quota_bytes_per_item: None,
                max_items: None,
                max_writes_per_minute: None,
                max_writes_per_hour: None,
            },
            StorageAreaKind::Managed => Self {
                quota_bytes: None,
                quota_bytes_per_item: None,
                max_items: None,
                max_writes_per_minute: None,
                max_writes_per_hour: None,
            },
        }
    }
}

/// Single key change delta in `chrome.storage.onChanged`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageChange {
    pub old_value: Option<Mv3Value>,
    pub new_value: Option<Mv3Value>,
}

/// Event emitted to `chrome.storage.onChanged` listeners whenever keys change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageChangeEvent {
    pub extension_id: ExtensionId,
    pub area: StorageAreaKind,
    pub changes: BTreeMap<String, StorageChange>,
}

/// Single `chrome.storage` area (`local`, `sync`, `session`, or `managed`)
/// implementing exact Chrome byte accounting (`key.len() + json_byte_len(val)`),
/// atomic quota enforcement, sync write-rate limiting, and `onChanged` delta generation.
#[derive(Debug, Clone)]
pub struct ExtensionStorageArea {
    extension_id: ExtensionId,
    kind: StorageAreaKind,
    quotas: StorageQuotaConfig,
    access_level: StorageAccessLevel,
    entries: BTreeMap<String, (Mv3Value, usize)>,
    total_bytes: usize,
    write_timestamps_ms: VecDeque<u64>,
}

impl ExtensionStorageArea {
    /// Creates a new storage area for `extension_id` and `kind`.
    pub fn new(
        extension_id: ExtensionId,
        kind: StorageAreaKind,
        quotas: StorageQuotaConfig,
    ) -> Self {
        Self {
            extension_id,
            kind,
            quotas,
            access_level: StorageAccessLevel::TrustedContexts,
            entries: BTreeMap::new(),
            total_bytes: 0,
            write_timestamps_ms: VecDeque::new(),
        }
    }

    /// Returns the area kind.
    pub fn kind(&self) -> StorageAreaKind {
        self.kind
    }

    /// Returns the current `StorageAccessLevel` (relevant for `Session`).
    pub fn access_level(&self) -> StorageAccessLevel {
        self.access_level
    }

    /// Updates `StorageAccessLevel` (e.g. `chrome.storage.session.setAccessLevel`).
    pub fn set_access_level(&mut self, level: StorageAccessLevel) {
        self.access_level = level;
    }

    /// Updates quota configuration (e.g. when `unlimitedStorage` is granted/revoked).
    pub fn set_quotas(&mut self, quotas: StorageQuotaConfig) {
        self.quotas = quotas;
    }

    /// Returns the current number of stored keys.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true if no keys are stored.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Computes bytes in use for specific `keys` (or total area bytes if `keys` is `None`).
    pub fn get_bytes_in_use(&self, keys: Option<&[&str]>) -> usize {
        match keys {
            None => self.total_bytes,
            Some(list) => list
                .iter()
                .filter_map(|k| self.entries.get(*k).map(|(_, sz)| *sz))
                .sum(),
        }
    }

    /// Retrieves values for specific `keys` (or all keys if `keys` is `None`).
    pub fn get(&self, keys: Option<&[&str]>) -> BTreeMap<String, Mv3Value> {
        let mut out = BTreeMap::new();
        match keys {
            None => {
                for (k, (v, _)) in &self.entries {
                    out.insert(k.clone(), v.clone());
                }
            }
            Some(list) => {
                for &k in list {
                    if let Some((v, _)) = self.entries.get(k) {
                        out.insert(k.to_string(), v.clone());
                    }
                }
            }
        }
        out
    }

    /// Retrieves a single key's value.
    pub fn get_one(&self, key: &str) -> Option<&Mv3Value> {
        self.entries.get(key).map(|(v, _)| v)
    }

    /// Atomically sets key-value pairs, enforcing per-item byte quota, total byte
    /// quota, max item count, and sync write-rate limits. Returns `Some(StorageChangeEvent)`
    /// containing only keys whose values actually changed (omitting no-op writes).
    pub fn set(
        &mut self,
        items: BTreeMap<String, Mv3Value>,
        now_ms: u64,
    ) -> Mv3Result<Option<StorageChangeEvent>> {
        if self.kind == StorageAreaKind::Managed {
            return Err(Mv3Error::StorageError(
                "chrome.storage.managed is read-only for extensions".to_string(),
            ));
        }
        if items.is_empty() {
            return Ok(None);
        }

        // Enforce write rate limits (e.g. chrome.storage.sync 120/min, 1800/hr)
        self.check_write_rate_limit(now_ms)?;

        // Pre-validate all items & compute projected byte/item totals atomically
        let mut new_sizes: Vec<(String, Mv3Value, usize)> = Vec::with_capacity(items.len());
        let mut projected_bytes = self.total_bytes;
        let mut projected_items = self.entries.len();

        for (k, v) in items {
            v.validate_structured_clone()?;
            let item_bytes = k.len().saturating_add(v.json_byte_len());
            if let Some(per_item_limit) = self.quotas.quota_bytes_per_item
                && item_bytes > per_item_limit {
                    return Err(Mv3Error::QuotaExceeded {
                        resource: format!("storage.{}.item({})", self.kind.as_str(), k),
                        limit: per_item_limit,
                        attempted: item_bytes,
                    });
                }
            if let Some((_, old_sz)) = self.entries.get(&k) {
                projected_bytes = projected_bytes.saturating_sub(*old_sz).saturating_add(item_bytes);
            } else {
                projected_items += 1;
                projected_bytes = projected_bytes.saturating_add(item_bytes);
            }
            new_sizes.push((k, v, item_bytes));
        }

        if let Some(max_items) = self.quotas.max_items
            && projected_items > max_items {
                return Err(Mv3Error::QuotaExceeded {
                    resource: format!("storage.{}.max_items", self.kind.as_str()),
                    limit: max_items,
                    attempted: projected_items,
                });
            }
        if let Some(quota_bytes) = self.quotas.quota_bytes
            && projected_bytes > quota_bytes {
                return Err(Mv3Error::QuotaExceeded {
                    resource: format!("storage.{}.quota_bytes", self.kind.as_str()),
                    limit: quota_bytes,
                    attempted: projected_bytes,
                });
            }

        // Commit all mutations and build change delta
        let mut changes = BTreeMap::new();
        for (k, v, sz) in new_sizes {
            let old = self.entries.insert(k.clone(), (v.clone(), sz));
            match old {
                Some((old_val, old_sz)) => {
                    self.total_bytes = self.total_bytes.saturating_sub(old_sz).saturating_add(sz);
                    if old_val != v {
                        changes.insert(
                            k,
                            StorageChange {
                                old_value: Some(old_val),
                                new_value: Some(v),
                            },
                        );
                    }
                }
                None => {
                    self.total_bytes = self.total_bytes.saturating_add(sz);
                    changes.insert(
                        k,
                        StorageChange {
                            old_value: None,
                            new_value: Some(v),
                        },
                    );
                }
            }
        }
        self.record_write(now_ms);

        if changes.is_empty() {
            Ok(None)
        } else {
            Ok(Some(StorageChangeEvent {
                extension_id: self.extension_id.clone(),
                area: self.kind,
                changes,
            }))
        }
    }

    /// Populates read-only enterprise policy entries for `StorageAreaKind::Managed`.
    pub fn set_managed_policy(&mut self, items: BTreeMap<String, Mv3Value>) -> Mv3Result<()> {
        if self.kind != StorageAreaKind::Managed {
            return Err(Mv3Error::StorageError(
                "set_managed_policy is only valid on StorageAreaKind::Managed".to_string(),
            ));
        }
        self.entries.clear();
        self.total_bytes = 0;
        for (k, v) in items {
            let sz = k.len().saturating_add(v.json_byte_len());
            self.total_bytes = self.total_bytes.saturating_add(sz);
            self.entries.insert(k, (v, sz));
        }
        Ok(())
    }

    /// Removes one or more keys, returning `Some(StorageChangeEvent)` for keys that existed.
    pub fn remove(
        &mut self,
        keys: &[&str],
        now_ms: u64,
    ) -> Mv3Result<Option<StorageChangeEvent>> {
        if self.kind == StorageAreaKind::Managed {
            return Err(Mv3Error::StorageError(
                "chrome.storage.managed is read-only for extensions".to_string(),
            ));
        }
        self.check_write_rate_limit(now_ms)?;

        let mut changes = BTreeMap::new();
        for &k in keys {
            if let Some((old_val, old_sz)) = self.entries.remove(k) {
                self.total_bytes = self.total_bytes.saturating_sub(old_sz);
                changes.insert(
                    k.to_string(),
                    StorageChange {
                        old_value: Some(old_val),
                        new_value: None,
                    },
                );
            }
        }
        self.record_write(now_ms);

        if changes.is_empty() {
            Ok(None)
        } else {
            Ok(Some(StorageChangeEvent {
                extension_id: self.extension_id.clone(),
                area: self.kind,
                changes,
            }))
        }
    }

    /// Clears all keys in this storage area, emitting `onChanged` for every removed key.
    pub fn clear(&mut self, now_ms: u64) -> Mv3Result<Option<StorageChangeEvent>> {
        if self.kind == StorageAreaKind::Managed {
            return Err(Mv3Error::StorageError(
                "chrome.storage.managed is read-only for extensions".to_string(),
            ));
        }
        self.check_write_rate_limit(now_ms)?;
        if self.entries.is_empty() {
            return Ok(None);
        }
        let mut changes = BTreeMap::new();
        for (k, (old_val, _)) in std::mem::take(&mut self.entries) {
            changes.insert(
                k,
                StorageChange {
                    old_value: Some(old_val),
                    new_value: None,
                },
            );
        }
        self.total_bytes = 0;
        self.record_write(now_ms);
        Ok(Some(StorageChangeEvent {
            extension_id: self.extension_id.clone(),
            area: self.kind,
            changes,
        }))
    }

    fn check_write_rate_limit(&mut self, now_ms: u64) -> Mv3Result<()> {
        if self.quotas.max_writes_per_minute.is_none() && self.quotas.max_writes_per_hour.is_none()
        {
            return Ok(());
        }
        // Evict timestamps older than 1 hour
        let one_hour_ago = now_ms.saturating_sub(3_600_000);
        while let Some(&front) = self.write_timestamps_ms.front() {
            if front < one_hour_ago {
                self.write_timestamps_ms.pop_front();
            } else {
                break;
            }
        }
        if let Some(max_hr) = self.quotas.max_writes_per_hour
            && self.write_timestamps_ms.len() >= max_hr {
                return Err(Mv3Error::QuotaExceeded {
                    resource: format!("storage.{}.writes_per_hour", self.kind.as_str()),
                    limit: max_hr,
                    attempted: self.write_timestamps_ms.len() + 1,
                });
            }
        if let Some(max_min) = self.quotas.max_writes_per_minute {
            let one_min_ago = now_ms.saturating_sub(60_000);
            let recent_min = self
                .write_timestamps_ms
                .iter()
                .rev()
                .take_while(|&&ts| ts >= one_min_ago)
                .count();
            if recent_min >= max_min {
                return Err(Mv3Error::QuotaExceeded {
                    resource: format!("storage.{}.writes_per_minute", self.kind.as_str()),
                    limit: max_min,
                    attempted: recent_min + 1,
                });
            }
        }
        Ok(())
    }

    fn record_write(&mut self, now_ms: u64) {
        if self.quotas.max_writes_per_minute.is_some() || self.quotas.max_writes_per_hour.is_some()
        {
            self.write_timestamps_ms.push_back(now_ms);
        }
    }
}

/// Manages `local`, `sync`, `session`, and `managed` storage areas across all
/// installed extensions, routing `onChanged` events and providing CRC-32
/// protected binary snapshot persistence for persistent areas.
#[derive(Debug, Default)]
pub struct ExtensionStorageManager {
    areas: BTreeMap<(ExtensionId, StorageAreaKind), ExtensionStorageArea>,
    change_events: VecDeque<StorageChangeEvent>,
}

impl ExtensionStorageManager {
    /// Creates an empty `ExtensionStorageManager`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Ensures all 4 storage areas exist for `ext` with quotas matching its permissions.
    pub fn init_extension(&mut self, ext: &InstalledExtension) {
        let unlimited = ext.has_permission(&Permission::UnlimitedStorage);
        for kind in [
            StorageAreaKind::Local,
            StorageAreaKind::Sync,
            StorageAreaKind::Session,
            StorageAreaKind::Managed,
        ] {
            let quotas = StorageQuotaConfig::for_area(kind, unlimited);
            self.areas
                .entry((ext.id.clone(), kind))
                .and_modify(|area| area.set_quotas(quotas.clone()))
                .or_insert_with(|| ExtensionStorageArea::new(ext.id.clone(), kind, quotas));
        }
    }

    /// Removes all storage areas for an uninstalled extension.
    pub fn remove_extension(&mut self, ext_id: &ExtensionId) {
        for kind in [
            StorageAreaKind::Local,
            StorageAreaKind::Sync,
            StorageAreaKind::Session,
            StorageAreaKind::Managed,
        ] {
            self.areas.remove(&(ext_id.clone(), kind));
        }
    }

    /// Clears all ephemeral `StorageAreaKind::Session` areas (called on browser restart).
    pub fn clear_all_session_storage(&mut self) {
        for ((_, kind), area) in &mut self.areas {
            if *kind == StorageAreaKind::Session {
                let _ = area.clear(0);
            }
        }
    }

    /// Returns whether untrusted contexts (content scripts) are allowed to access
    /// `chrome.storage.session` for `ext_id`.
    pub fn is_session_untrusted_allowed(&self, ext_id: &ExtensionId) -> bool {
        self.areas
            .get(&(ext_id.clone(), StorageAreaKind::Session))
            .is_some_and(|a| a.access_level() == StorageAccessLevel::TrustedAndUntrustedContexts)
    }

    /// Sets `StorageAccessLevel` for `chrome.storage.session` of `ext_id`.
    pub fn set_session_access_level(
        &mut self,
        ext_id: &ExtensionId,
        level: StorageAccessLevel,
        registry: &ExtensionRegistry,
    ) -> Mv3Result<()> {
        let ext = require_storage_permission(ext_id, registry)?;
        self.init_extension(ext);
        if let Some(area) = self.areas.get_mut(&(ext_id.clone(), StorageAreaKind::Session)) {
            area.set_access_level(level);
        }
        Ok(())
    }

    /// Reads keys from `(ext_id, area_kind)` with permission and session access-level enforcement.
    pub fn get(
        &mut self,
        ext_id: &ExtensionId,
        area_kind: StorageAreaKind,
        keys: Option<&[&str]>,
        from_untrusted_content_script: bool,
        registry: &ExtensionRegistry,
    ) -> Mv3Result<BTreeMap<String, Mv3Value>> {
        let ext = require_storage_permission(ext_id, registry)?;
        self.init_extension(ext);
        let area = self
            .areas
            .get(&(ext_id.clone(), area_kind))
            .ok_or_else(|| Mv3Error::StorageError("storage area not initialized".to_string()))?;
        if area_kind == StorageAreaKind::Session
            && from_untrusted_content_script
            && area.access_level() != StorageAccessLevel::TrustedAndUntrustedContexts
        {
            return Err(Mv3Error::PermissionDenied(
                "chrome.storage.session is restricted to TRUSTED_CONTEXTS".to_string(),
            ));
        }
        Ok(area.get(keys))
    }

    /// Writes key-value pairs to `(ext_id, area_kind)`, queues `onChanged` deltas,
    /// and wakes the extension's background service worker if values changed.
    pub fn set(
        &mut self,
        ext_id: &ExtensionId,
        area_kind: StorageAreaKind,
        items: BTreeMap<String, Mv3Value>,
        from_untrusted_content_script: bool,
        now_ms: u64,
        registry: &mut ExtensionRegistry,
    ) -> Mv3Result<Option<StorageChangeEvent>> {
        {
            let ext = require_storage_permission(ext_id, registry)?;
            self.init_extension(ext);
        }
        let area = self
            .areas
            .get_mut(&(ext_id.clone(), area_kind))
            .ok_or_else(|| Mv3Error::StorageError("storage area not initialized".to_string()))?;
        if area_kind == StorageAreaKind::Session
            && from_untrusted_content_script
            && area.access_level() != StorageAccessLevel::TrustedAndUntrustedContexts
        {
            return Err(Mv3Error::PermissionDenied(
                "chrome.storage.session is restricted to TRUSTED_CONTEXTS".to_string(),
            ));
        }
        let event = area.set(items, now_ms)?;
        if let Some(ref ev) = event {
            self.change_events.push_back(ev.clone());
            registry.wake_service_worker(
                ext_id,
                ServiceWorkerWakeReason::StorageChanged(area_kind),
                now_ms,
            );
        }
        Ok(event)
    }

    /// Removes keys from `(ext_id, area_kind)` and queues `onChanged` deltas.
    pub fn remove(
        &mut self,
        ext_id: &ExtensionId,
        area_kind: StorageAreaKind,
        keys: &[&str],
        from_untrusted_content_script: bool,
        now_ms: u64,
        registry: &mut ExtensionRegistry,
    ) -> Mv3Result<Option<StorageChangeEvent>> {
        {
            let ext = require_storage_permission(ext_id, registry)?;
            self.init_extension(ext);
        }
        let area = self
            .areas
            .get_mut(&(ext_id.clone(), area_kind))
            .ok_or_else(|| Mv3Error::StorageError("storage area not initialized".to_string()))?;
        if area_kind == StorageAreaKind::Session
            && from_untrusted_content_script
            && area.access_level() != StorageAccessLevel::TrustedAndUntrustedContexts
        {
            return Err(Mv3Error::PermissionDenied(
                "chrome.storage.session is restricted to TRUSTED_CONTEXTS".to_string(),
            ));
        }
        let event = area.remove(keys, now_ms)?;
        if let Some(ref ev) = event {
            self.change_events.push_back(ev.clone());
            registry.wake_service_worker(
                ext_id,
                ServiceWorkerWakeReason::StorageChanged(area_kind),
                now_ms,
            );
        }
        Ok(event)
    }

    /// Clears `(ext_id, area_kind)` and queues `onChanged` deltas.
    pub fn clear(
        &mut self,
        ext_id: &ExtensionId,
        area_kind: StorageAreaKind,
        from_untrusted_content_script: bool,
        now_ms: u64,
        registry: &mut ExtensionRegistry,
    ) -> Mv3Result<Option<StorageChangeEvent>> {
        {
            let ext = require_storage_permission(ext_id, registry)?;
            self.init_extension(ext);
        }
        let area = self
            .areas
            .get_mut(&(ext_id.clone(), area_kind))
            .ok_or_else(|| Mv3Error::StorageError("storage area not initialized".to_string()))?;
        if area_kind == StorageAreaKind::Session
            && from_untrusted_content_script
            && area.access_level() != StorageAccessLevel::TrustedAndUntrustedContexts
        {
            return Err(Mv3Error::PermissionDenied(
                "chrome.storage.session is restricted to TRUSTED_CONTEXTS".to_string(),
            ));
        }
        let event = area.clear(now_ms)?;
        if let Some(ref ev) = event {
            self.change_events.push_back(ev.clone());
            registry.wake_service_worker(
                ext_id,
                ServiceWorkerWakeReason::StorageChanged(area_kind),
                now_ms,
            );
        }
        Ok(event)
    }

    /// Returns bytes currently in use for `(ext_id, area_kind)`.
    pub fn get_bytes_in_use(
        &self,
        ext_id: &ExtensionId,
        area_kind: StorageAreaKind,
        keys: Option<&[&str]>,
    ) -> usize {
        self.areas
            .get(&(ext_id.clone(), area_kind))
            .map_or(0, |a| a.get_bytes_in_use(keys))
    }

    /// Direct reference to a storage area (e.g. for enterprise `set_managed_policy` or inspection).
    pub fn area(&self, ext_id: &ExtensionId, kind: StorageAreaKind) -> Option<&ExtensionStorageArea> {
        self.areas.get(&(ext_id.clone(), kind))
    }

    /// Direct mutable reference to a storage area.
    pub fn area_mut(
        &mut self,
        ext_id: &ExtensionId,
        kind: StorageAreaKind,
    ) -> Option<&mut ExtensionStorageArea> {
        self.areas.get_mut(&(ext_id.clone(), kind))
    }

    /// Drains all queued `chrome.storage.onChanged` events.
    pub fn drain_change_events(&mut self) -> Vec<StorageChangeEvent> {
        self.change_events.drain(..).collect()
    }

    /// Encodes all persistent (`Local` and `Sync`) storage areas into a CRC-32
    /// protected binary snapshot (excludes ephemeral `Session` storage).
    pub fn encode_persistent_snapshot(&self) -> Vec<u8> {
        let mut payload_enc = BinaryEncoder::with_capacity(256);
        payload_enc.write_u16(STORAGE_SNAPSHOT_VERSION);

        let persistent: Vec<&ExtensionStorageArea> = self
            .areas
            .values()
            .filter(|a| matches!(a.kind, StorageAreaKind::Local | StorageAreaKind::Sync))
            .collect();
        payload_enc.write_u32(persistent.len() as u32);
        for area in persistent {
            payload_enc.write_str(area.extension_id.as_str());
            payload_enc.write_u8(area.kind.tag());
            payload_enc.write_u32(area.entries.len() as u32);
            for (k, (v, _)) in &area.entries {
                payload_enc.write_str(k);
                let json = v.to_json_string();
                payload_enc.write_str(&json);
            }
        }
        let payload = payload_enc.into_bytes();
        let mut crc = Crc32Hasher::new();
        crc.update(&payload);
        let checksum = crc.finalize();

        let mut frame = Vec::with_capacity(12 + payload.len());
        frame.extend_from_slice(&STORAGE_SNAPSHOT_MAGIC);
        frame.extend_from_slice(&checksum.to_be_bytes());
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&payload);
        frame
    }

    /// Restores persistent (`Local` and `Sync`) storage areas from a CRC-32
    /// verified binary snapshot.
    pub fn decode_persistent_snapshot(
        &mut self,
        bytes: &[u8],
        registry: &ExtensionRegistry,
    ) -> Mv3Result<usize> {
        if bytes.len() < 12 {
            return Err(Mv3Error::SerializationError(
                "storage snapshot too short".to_string(),
            ));
        }
        if bytes[..4] != STORAGE_SNAPSHOT_MAGIC {
            return Err(Mv3Error::SerializationError(
                "invalid storage snapshot magic header".to_string(),
            ));
        }
        let mut header_dec = BinaryDecoder::new(&bytes[4..12]);
        let expected_crc = header_dec
            .read_u32()
            .map_err(|e| Mv3Error::SerializationError(format!("header crc decode: {e}")))?;
        let payload_len = header_dec
            .read_u32()
            .map_err(|e| Mv3Error::SerializationError(format!("header len decode: {e}")))?
            as usize;
        if bytes.len() != 12 + payload_len {
            return Err(Mv3Error::SerializationError(format!(
                "snapshot length mismatch: expected {}, got {}",
                12 + payload_len,
                bytes.len()
            )));
        }
        let payload = &bytes[12..];
        let mut crc = Crc32Hasher::new();
        crc.update(payload);
        let actual_crc = crc.finalize();
        if actual_crc != expected_crc {
            return Err(Mv3Error::SerializationError(format!(
                "CRC-32 mismatch: expected 0x{expected_crc:08x}, got 0x{actual_crc:08x}"
            )));
        }

        let mut dec = BinaryDecoder::new(payload);
        let version = dec
            .read_u16()
            .map_err(|e| Mv3Error::SerializationError(format!("version decode: {e}")))?;
        if version != STORAGE_SNAPSHOT_VERSION {
            return Err(Mv3Error::SerializationError(format!(
                "unsupported snapshot version {version}"
            )));
        }
        let area_count = dec
            .read_u32()
            .map_err(|e| Mv3Error::SerializationError(format!("area count decode: {e}")))?
            as usize;

        let mut restored_entries = 0usize;
        for _ in 0..area_count {
            let ext_str = dec
                .read_str()
                .map_err(|e| Mv3Error::SerializationError(format!("ext id decode: {e}")))?;
            let ext_id = ExtensionId::parse(&ext_str)?;
            let kind_tag = dec
                .read_u8()
                .map_err(|e| Mv3Error::SerializationError(format!("kind tag decode: {e}")))?;
            let kind = StorageAreaKind::from_tag(kind_tag)?;
            let entry_count = dec
                .read_u32()
                .map_err(|e| Mv3Error::SerializationError(format!("entry count decode: {e}")))?
                as usize;

            let mut kv = BTreeMap::new();
            for _ in 0..entry_count {
                let k = dec
                    .read_str()
                    .map_err(|e| Mv3Error::SerializationError(format!("key decode: {e}")))?;
                let v_json = dec
                    .read_str()
                    .map_err(|e| Mv3Error::SerializationError(format!("val decode: {e}")))?;
                let val = Mv3Value::parse_json(&v_json)?;
                kv.insert(k, val);
                restored_entries += 1;
            }

            let unlimited = registry
                .get(&ext_id)
                .is_some_and(|e| e.has_permission(&Permission::UnlimitedStorage));
            let quotas = StorageQuotaConfig::for_area(kind, unlimited);
            let mut area = ExtensionStorageArea::new(ext_id.clone(), kind, quotas);
            let _ = area.set(kv, 0)?;
            self.areas.insert((ext_id, kind), area);
        }

        Ok(restored_entries)
    }
}

fn require_storage_permission<'a>(
    ext_id: &ExtensionId,
    registry: &'a ExtensionRegistry,
) -> Mv3Result<&'a InstalledExtension> {
    let ext = registry
        .get(ext_id)
        .ok_or_else(|| Mv3Error::ExtensionNotFound(ext_id.to_string()))?;
    if !ext.is_enabled() {
        return Err(Mv3Error::ExtensionDisabled(ext_id.to_string()));
    }
    if !ext.has_permission(&Permission::Storage) {
        return Err(Mv3Error::PermissionDenied(format!(
            "extension '{ext_id}' lacks 'storage' permission"
        )));
    }
    Ok(ext)
}

// ============================================================================
// Section 15: Unified `Mv3ExtensionRuntime` Facade & Telemetry
// ============================================================================

/// Summary telemetry snapshot of the MV3 extensions runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeTelemetry {
    pub installed_extensions: usize,
    pub enabled_extensions: usize,
    pub total_active_dnr_rules: usize,
    pub security_audit_violations: usize,
}

/// Unified Chrome Manifest V3 Extensions Runtime coordinating:
/// - `ExtensionRegistry` (manifest validation, permissions, service worker lifecycle)
/// - `DnrRuleEngine` (`declarativeNetRequest` static/dynamic/session rulesets)
/// - `ContentScriptScheduler` (static & dynamic content script injection plans)
/// - `IsolatedWorldGuard` (V8 isolated-world access control & audit log)
/// - `ExtensionMessageBus` (`sendMessage` RPC & long-lived `MessagePort`s)
/// - `ExtensionStorageManager` (`chrome.storage.{local, sync, session, managed}`)
#[derive(Debug, Default)]
pub struct Mv3ExtensionRuntime {
    pub registry: ExtensionRegistry,
    pub dnr: DnrRuleEngine,
    pub content_scripts: ContentScriptScheduler,
    pub isolated_world: IsolatedWorldGuard,
    pub message_bus: ExtensionMessageBus,
    pub storage: ExtensionStorageManager,
}

impl Mv3ExtensionRuntime {
    /// Creates a new `Mv3ExtensionRuntime` with default Chrome MV3 quotas.
    pub fn new() -> Self {
        Self {
            registry: ExtensionRegistry::new(),
            dnr: DnrRuleEngine::default(),
            content_scripts: ContentScriptScheduler::new(),
            isolated_world: IsolatedWorldGuard::new(),
            message_bus: ExtensionMessageBus::default(),
            storage: ExtensionStorageManager::new(),
        }
    }

    /// Parses and validates a Manifest V3 JSON string, installs the extension,
    /// initializes its storage areas, and wakes its background service worker.
    pub fn install_from_json(&mut self, manifest_json: &str, now_ms: u64) -> Mv3Result<ExtensionId> {
        let manifest = Mv3Manifest::from_json(manifest_json)?;
        self.install_manifest(manifest, now_ms)
    }

    /// Installs a validated `Mv3Manifest`, initializing storage and waking its service worker.
    pub fn install_manifest(&mut self, manifest: Mv3Manifest, now_ms: u64) -> Mv3Result<ExtensionId> {
        let ext_id = self.registry.install(manifest)?;
        if let Some(ext) = self.registry.get(&ext_id) {
            self.storage.init_extension(ext);
        }
        self.registry
            .wake_service_worker(&ext_id, ServiceWorkerWakeReason::Install, now_ms);
        Ok(ext_id)
    }

    /// Disables an extension and disconnects all of its active `MessagePort`s.
    pub fn disable_extension(&mut self, ext_id: &ExtensionId, now_ms: u64) -> Mv3Result<()> {
        self.message_bus
            .disconnect_extension(ext_id, now_ms, &mut self.registry);
        self.registry.disable(ext_id)
    }

    /// Enables a previously disabled extension.
    pub fn enable_extension(&mut self, ext_id: &ExtensionId) -> Mv3Result<()> {
        self.registry.enable(ext_id)
    }

    /// Completely uninstalls an extension, tearing down ports, DNR rules, dynamic
    /// content scripts, storage areas, and registry entry.
    pub fn uninstall_extension(&mut self, ext_id: &ExtensionId, now_ms: u64) -> Mv3Result<()> {
        self.message_bus
            .disconnect_extension(ext_id, now_ms, &mut self.registry);
        self.dnr.remove_extension(ext_id);
        self.content_scripts.remove_extension(ext_id);
        self.storage.remove_extension(ext_id);
        let _ = self.registry.uninstall(ext_id)?;
        Ok(())
    }

    /// Evaluates a network request through `DnrRuleEngine` against all enabled extensions.
    pub fn evaluate_network_request(
        &mut self,
        ctx: &DnrRequestContext,
    ) -> Mv3Result<DnrEvaluationResult> {
        self.dnr.evaluate(ctx, &self.registry)
    }

    /// Handles a frame navigation: disconnects stale `MessagePort`s on that frame,
    /// revokes `activeTab` grants on main-frame navigations, and computes the
    /// `ContentScriptInjectionPlan` for the new document.
    pub fn on_frame_navigation(
        &mut self,
        frame: &FrameNavigationContext,
        now_ms: u64,
    ) -> ContentScriptInjectionPlan {
        self.message_bus
            .disconnect_frame(frame.tab_id, frame.frame_id, now_ms, &mut self.registry);
        if frame.is_main_frame {
            self.registry.revoke_active_tab_for_tab(frame.tab_id);
        }
        self.content_scripts
            .compute_injection_plan(frame, &self.registry)
    }

    /// Handles tab closure: disconnects all ports, revokes `activeTab`, and clears DNR frame allowlists.
    pub fn on_tab_closed(&mut self, tab_id: u64, now_ms: u64) {
        self.message_bus
            .disconnect_tab(tab_id, now_ms, &mut self.registry);
        self.registry.revoke_active_tab_for_tab(tab_id);
        self.dnr.clear_tab_allowlists(tab_id);
    }

    /// Checks an isolated-world access request, consulting `storage` for session access level.
    pub fn check_isolated_world_access(
        &mut self,
        context: &ExecutionContextKind,
        action: &IsolatedWorldAccessKind,
    ) -> IsolatedWorldDecision {
        let session_untrusted = match context {
            ExecutionContextKind::ContentScriptIsolatedWorld { extension_id, .. }
            | ExecutionContextKind::ExtensionPage { extension_id, .. }
            | ExecutionContextKind::ServiceWorker { extension_id } => {
                self.storage.is_session_untrusted_allowed(extension_id)
            }
            ExecutionContextKind::PageMainWorld { .. } => false,
        };
        self.isolated_world
            .check_access(context, action, &self.registry, session_untrusted)
    }

    /// Returns a summary telemetry snapshot of the runtime.
    pub fn telemetry(&self) -> RuntimeTelemetry {
        let enabled = self.registry.enabled_extensions();
        let total_active_dnr_rules = enabled
            .iter()
            .map(|e| self.dnr.active_rule_count(&e.id))
            .sum();
        RuntimeTelemetry {
            installed_extensions: self.registry.len(),
            enabled_extensions: enabled.len(),
            total_active_dnr_rules,
            security_audit_violations: self.isolated_world.audit_log().len(),
        }
    }
}
