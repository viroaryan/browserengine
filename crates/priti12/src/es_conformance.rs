//! Phase 6/10: priti12 ECMAScript Conformance, Annex B, RegExp /v Sets, Float16,
//! Error.isError, Promise.try, Math.sumPrecise & Strict-Mode Early Errors (`E-13..E-17`).
//!
//! This module implements five high-precision ECMAScript 2024/2025/2026 conformance subsystems:
//! - `E-13`: Annex B Legacy Web Compatibility (`AnnexBStringHtmlMethods`, `AnnexBHtmlParser`,
//!   `OctalEscapeDecoder`, `AnnexBDateYear`, `BlockLevelFunctionHoister`).
//! - `E-14`: IEEE 754-2008 Binary16 (`Float16`, `f64_to_f16_bits`, `f16_bits_to_f64`,
//!   `math_f16round`, `Float16ArrayBuffer`, `DataViewFloat16`).
//! - `E-15`: RegExp `/v` Unicode Sets (`UnicodeSetExpr`, `UnicodeSetParser`,
//!   `UnicodeSetEvaluator`, `DuplicateNamedGroupValidator`, `RegExpEscape`).
//! - `E-16`: ES2025/2026 Built-Ins (`MathSumPrecise`, `PromiseTryCoordinator`,
//!   `ErrorIsErrorClassifier`, `ObjectGroupByEngine`, `ArrayFromAsyncCollector`).
//! - `E-17`: Unicode Identifier & Strict-Mode Early Error Validator (`EsIdentifierValidator`,
//!   `StrictModeAudit`, `EarlyErrorChecker`, `EsConformanceSuite`).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

// ============================================================================
// Shared ECMAScript Value & Error Primitives
// ============================================================================

/// Lightweight ECMAScript value representation used across conformance engines
/// (`Promise.try`, `Object.groupBy`, `Map.groupBy`, `Array.fromAsync`, `Error.isError`).
#[derive(Debug, Clone)]
pub enum ConformanceValue {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Symbol {
        id: u64,
        description: Option<String>,
    },
    Object {
        id: u64,
        realm: RealmId,
        prototype_name: Option<String>,
        properties: BTreeMap<String, ConformanceValue>,
        is_proxy: bool,
    },
    Error {
        id: u64,
        realm: RealmId,
        kind: ErrorBrandKind,
        name: String,
        message: String,
        cause: Option<Box<ConformanceValue>>,
    },
    Array(Vec<ConformanceValue>),
}

impl ConformanceValue {
    /// ECMAScript `SameValueZero` comparison (NaN == NaN, -0.0 == +0.0).
    pub fn same_value_zero(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Undefined, Self::Undefined) => true,
            (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Number(a), Self::Number(b)) => {
                if a.is_nan() && b.is_nan() {
                    true
                } else {
                    *a == *b
                }
            }
            (Self::String(a), Self::String(b)) => a == b,
            (Self::Symbol { id: a, .. }, Self::Symbol { id: b, .. }) => a == b,
            (Self::Object { id: a, .. }, Self::Object { id: b, .. }) => a == b,
            (Self::Error { id: a, .. }, Self::Error { id: b, .. }) => a == b,
            (Self::Array(a), Self::Array(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b.iter())
                        .all(|(x, y)| x.same_value_zero(y))
            }
            _ => false,
        }
    }

    /// ECMAScript `SameValue` comparison (NaN == NaN, -0.0 != +0.0).
    pub fn same_value(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Number(a), Self::Number(b)) => {
                if a.is_nan() && b.is_nan() {
                    true
                } else if *a == 0.0 && *b == 0.0 {
                    a.is_sign_negative() == b.is_sign_negative()
                } else {
                    *a == *b
                }
            }
            _ => self.same_value_zero(other),
        }
    }

    /// Converts this value to an ECMAScript property key string (`ToPropertyKey`).
    pub fn to_property_key(&self) -> String {
        match self {
            Self::Undefined => "undefined".to_string(),
            Self::Null => "null".to_string(),
            Self::Bool(b) => if *b { "true" } else { "false" }.to_string(),
            Self::Number(n) => format_es_number(*n),
            Self::String(s) => s.clone(),
            Self::Symbol { id, description } => match description {
                Some(desc) => format!("Symbol({desc})#{id}"),
                None => format!("Symbol()#{id}"),
            },
            Self::Object { .. } => "[object Object]".to_string(),
            Self::Error { name, message, .. } => {
                if message.is_empty() {
                    name.clone()
                } else {
                    format!("{name}: {message}")
                }
            }
            Self::Array(items) => items
                .iter()
                .map(|v| match v {
                    Self::Undefined | Self::Null => String::new(),
                    other => other.to_property_key(),
                })
                .collect::<Vec<_>>()
                .join(","),
        }
    }
}

impl PartialEq for ConformanceValue {
    fn eq(&self, other: &Self) -> bool {
        self.same_value(other)
    }
}

/// Identifies an ECMAScript Realm for cross-realm brand checks (`Error.isError`, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RealmId(pub u64);

/// Internal `[[ErrorData]]` brand kinds recognized by ES2025 `Error.isError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorBrandKind {
    Error,
    EvalError,
    RangeError,
    ReferenceError,
    SyntaxError,
    TypeError,
    UriError,
    AggregateError,
    SuppressedError,
    DomException,
}

impl ErrorBrandKind {
    /// Canonical ECMAScript constructor name for this error brand.
    pub fn canonical_name(self) -> &'static str {
        match self {
            Self::Error => "Error",
            Self::EvalError => "EvalError",
            Self::RangeError => "RangeError",
            Self::ReferenceError => "ReferenceError",
            Self::SyntaxError => "SyntaxError",
            Self::TypeError => "TypeError",
            Self::UriError => "URIError",
            Self::AggregateError => "AggregateError",
            Self::SuppressedError => "SuppressedError",
            Self::DomException => "DOMException",
        }
    }
}

/// Formats an `f64` according to ECMAScript `Number::toString(x, 10)` conventions
/// for common values (signed zero becomes `"0"`, infinities become `"Infinity"` / `"-Infinity"`).
pub fn format_es_number(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n == 0.0 {
        return "0".to_string();
    }
    if n.is_infinite() {
        return if n.is_sign_negative() {
            "-Infinity".to_string()
        } else {
            "Infinity".to_string()
        };
    }
    if n.fract() == 0.0 && n.abs() < 1e21 {
        let i = n as i128;
        return i.to_string();
    }
    format!("{n}")
}

/// Returns true if `c` is an ECMAScript `WhiteSpace` or `LineTerminator` code point.
pub fn is_es_whitespace_or_line_terminator(c: char) -> bool {
    is_es_whitespace(c) || is_es_line_terminator(c)
}

/// Returns true if `c` is an ECMAScript `WhiteSpace` code point (ES2025 §12.2).
pub fn is_es_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}' // TAB
        | '\u{000B}' // VT
        | '\u{000C}' // FF
        | '\u{0020}' // SP
        | '\u{00A0}' // NBSP
        | '\u{FEFF}' // ZWNBSP / BOM
        | '\u{1680}' // OGHAM SPACE MARK
        | '\u{2000}'..='\u{200A}' // EN QUAD .. HAIR SPACE
        | '\u{202F}' // NARROW NO-BREAK SPACE
        | '\u{205F}' // MEDIUM MATHEMATICAL SPACE
        | '\u{3000}' // IDEOGRAPHIC SPACE
    )
}

/// Returns true if `c` is an ECMAScript `LineTerminator` code point (ES2025 §12.3).
pub fn is_es_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

// ============================================================================
// E-13: Annex B Legacy Web Compatibility
// ============================================================================

/// ES2025 Annex B §B.2.2 `String.prototype` legacy HTML wrapper methods,
/// §B.2.2.1 `substr`, `trimLeft`/`trimRight`, and §B.2.1 `escape`/`unescape`.
pub struct AnnexBStringHtmlMethods;

impl AnnexBStringHtmlMethods {
    /// ES2025 §B.2.2.1.1 `CreateHTML(string, tag, attribute, value)`.
    ///
    /// Escapes every `"` in `value` as `&quot;` when `attribute` is non-empty.
    pub fn create_html(string: &str, tag: &str, attribute: &str, value: &str) -> String {
        let mut out = String::with_capacity(
            string.len() + tag.len() * 2 + attribute.len() + value.len() + 12,
        );
        out.push('<');
        out.push_str(tag);
        if !attribute.is_empty() {
            out.push(' ');
            out.push_str(attribute);
            out.push_str("=\"");
            for ch in value.chars() {
                if ch == '"' {
                    out.push_str("&quot;");
                } else {
                    out.push(ch);
                }
            }
            out.push('"');
        }
        out.push('>');
        out.push_str(string);
        out.push_str("</");
        out.push_str(tag);
        out.push('>');
        out
    }

    /// `String.prototype.anchor(name)` -> `<a name="...">str</a>`.
    pub fn anchor(this_str: &str, name: &str) -> String {
        Self::create_html(this_str, "a", "name", name)
    }

    /// `String.prototype.big()` -> `<big>str</big>`.
    pub fn big(this_str: &str) -> String {
        Self::create_html(this_str, "big", "", "")
    }

    /// `String.prototype.blink()` -> `<blink>str</blink>`.
    pub fn blink(this_str: &str) -> String {
        Self::create_html(this_str, "blink", "", "")
    }

    /// `String.prototype.bold()` -> `<b>str</b>`.
    pub fn bold(this_str: &str) -> String {
        Self::create_html(this_str, "b", "", "")
    }

    /// `String.prototype.fixed()` -> `<tt>str</tt>`.
    pub fn fixed(this_str: &str) -> String {
        Self::create_html(this_str, "tt", "", "")
    }

    /// `String.prototype.fontcolor(color)` -> `<font color="...">str</font>`.
    pub fn fontcolor(this_str: &str, color: &str) -> String {
        Self::create_html(this_str, "font", "color", color)
    }

    /// `String.prototype.fontsize(size)` -> `<font size="...">str</font>`.
    pub fn fontsize(this_str: &str, size: &str) -> String {
        Self::create_html(this_str, "font", "size", size)
    }

    /// `String.prototype.italics()` -> `<i>str</i>`.
    pub fn italics(this_str: &str) -> String {
        Self::create_html(this_str, "i", "", "")
    }

    /// `String.prototype.link(url)` -> `<a href="...">str</a>`.
    pub fn link(this_str: &str, url: &str) -> String {
        Self::create_html(this_str, "a", "href", url)
    }

    /// `String.prototype.small()` -> `<small>str</small>`.
    pub fn small(this_str: &str) -> String {
        Self::create_html(this_str, "small", "", "")
    }

    /// `String.prototype.strike()` -> `<strike>str</strike>`.
    pub fn strike(this_str: &str) -> String {
        Self::create_html(this_str, "strike", "", "")
    }

    /// `String.prototype.sub()` -> `<sub>str</sub>`.
    pub fn sub(this_str: &str) -> String {
        Self::create_html(this_str, "sub", "", "")
    }

    /// `String.prototype.sup()` -> `<sup>str</sup>`.
    pub fn sup(this_str: &str) -> String {
        Self::create_html(this_str, "sup", "", "")
    }

    /// ES2025 §B.2.2.1 `String.prototype.substr(start, length)` operating on UTF-16 code units.
    pub fn substr(this_str: &str, start: f64, length: Option<f64>) -> String {
        let units: Vec<u16> = this_str.encode_utf16().collect();
        let size = units.len() as i64;

        let int_start = to_integer_or_infinity_i64(start, size);
        if int_start == i64::MAX {
            return String::new();
        }
        let int_start = if int_start == i64::MIN {
            0
        } else if int_start < 0 {
            (size + int_start).max(0)
        } else {
            int_start
        };

        let int_length = match length {
            None => size,
            Some(l) => {
                if l.is_nan() || l <= 0.0 {
                    return String::new();
                }
                if l.is_infinite() {
                    size
                } else {
                    (l.trunc() as i64).min(size)
                }
            }
        };

        if int_start >= size || int_length <= 0 {
            return String::new();
        }

        let int_end = (int_start.saturating_add(int_length)).min(size);
        let slice = &units[int_start as usize..int_end as usize];
        String::from_utf16_lossy(slice)
    }

    /// ES2025 §B.2.2.15 `String.prototype.trimLeft()` alias for `trimStart`.
    pub fn trim_left(this_str: &str) -> &str {
        this_str.trim_start_matches(is_es_whitespace_or_line_terminator)
    }

    /// ES2025 §B.2.2.16 `String.prototype.trimRight()` alias for `trimEnd`.
    pub fn trim_right(this_str: &str) -> &str {
        this_str.trim_end_matches(is_es_whitespace_or_line_terminator)
    }

    /// ES2025 §B.2.1.1 `escape(string)` operating on UTF-16 code units.
    ///
    /// Unescaped set: `A-Z`, `a-z`, `0-9`, `@`, `*`, `_`, `+`, `-`, `.`, `/`.
    /// Code units `< 256` encode as `%XX`; code units `>= 256` encode as `%uXXXX`.
    pub fn escape(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        for cu in input.encode_utf16() {
            if cu < 128 && is_escape_unencoded_ascii(cu as u8) {
                out.push(cu as u8 as char);
            } else if cu < 256 {
                out.push('%');
                push_hex_upper(&mut out, (cu >> 4) as u8);
                push_hex_upper(&mut out, (cu & 0x0F) as u8);
            } else {
                out.push_str("%u");
                push_hex_upper(&mut out, ((cu >> 12) & 0x0F) as u8);
                push_hex_upper(&mut out, ((cu >> 8) & 0x0F) as u8);
                push_hex_upper(&mut out, ((cu >> 4) & 0x0F) as u8);
                push_hex_upper(&mut out, (cu & 0x0F) as u8);
            }
        }
        out
    }

    /// ES2025 §B.2.1.2 `unescape(string)` operating on UTF-16 code units.
    ///
    /// Decodes `%uXXXX` and `%XX`; malformed `%` sequences are preserved verbatim.
    pub fn unescape(input: &str) -> String {
        let units: Vec<u16> = input.encode_utf16().collect();
        let len = units.len();
        let mut out_units: Vec<u16> = Vec::with_capacity(len);
        let mut k = 0;

        while k < len {
            let c = units[k];
            if c == b'%' as u16 {
                if k + 6 <= len && units[k + 1] == b'u' as u16 {
                    if let (Some(h0), Some(h1), Some(h2), Some(h3)) = (
                        hex_val_u16(units[k + 2]),
                        hex_val_u16(units[k + 3]),
                        hex_val_u16(units[k + 4]),
                        hex_val_u16(units[k + 5]),
                    ) {
                        let code = (h0 << 12) | (h1 << 8) | (h2 << 4) | h3;
                        out_units.push(code);
                        k += 6;
                        continue;
                    }
                }
                if k + 3 <= len {
                    if let (Some(h0), Some(h1)) =
                        (hex_val_u16(units[k + 1]), hex_val_u16(units[k + 2]))
                    {
                        let code = (h0 << 4) | h1;
                        out_units.push(code);
                        k += 3;
                        continue;
                    }
                }
            }
            out_units.push(c);
            k += 1;
        }

        String::from_utf16_lossy(&out_units)
    }
}

fn is_escape_unencoded_ascii(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'@' | b'*' | b'_' | b'+' | b'-' | b'.' | b'/')
}

fn push_hex_upper(out: &mut String, nibble: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push(HEX[(nibble & 0x0F) as usize] as char);
}

fn hex_val_u16(cu: u16) -> Option<u16> {
    match cu {
        0x30..=0x39 => Some(cu - 0x30),
        0x41..=0x46 => Some(cu - 0x41 + 10),
        0x61..=0x66 => Some(cu - 0x61 + 10),
        _ => None,
    }
}

fn to_integer_or_infinity_i64(val: f64, clamp_bound: i64) -> i64 {
    if val.is_nan() || val == 0.0 {
        return 0;
    }
    if val.is_infinite() {
        return if val.is_sign_negative() {
            i64::MIN
        } else {
            i64::MAX
        };
    }
    let t = val.trunc();
    if t > clamp_bound as f64 {
        clamp_bound
    } else if t < -(clamp_bound as f64) {
        -clamp_bound
    } else {
        t as i64
    }
}

/// Kind of Annex B HTML-like comment recognized by `AnnexBHtmlParser`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HtmlCommentKind {
    /// `<!-- ...` (valid anywhere in a Script, not in a Module).
    SingleLineOpen,
    /// `--> ...` (valid only at start of line or after a line-terminating multi-line comment).
    SingleLineClose,
}

/// Source span of an HTML-like comment detected in ECMAScript source text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlCommentSpan {
    pub kind: HtmlCommentKind,
    pub byte_start: usize,
    pub byte_end: usize,
    pub line: usize,
    pub column: usize,
    pub text: String,
}

/// Diagnostic produced when parsing Annex B HTML-like comments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnexBHtmlDiagnostic {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

/// Result of scanning ECMAScript source with `AnnexBHtmlParser`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlCommentScanResult {
    /// Source text with recognized Annex B HTML comments stripped (replaced with spaces
    /// up to the line terminator, preserving line numbers).
    pub stripped_source: String,
    /// Every recognized HTML-like comment span.
    pub comments: Vec<HtmlCommentSpan>,
    /// Diagnostics (e.g., HTML-like comment encountered in Module goal).
    pub diagnostics: Vec<AnnexBHtmlDiagnostic>,
}

/// ES2025 Annex B §B.1.3 HTML-like Comment scanner (`<!--` and `-->`).
///
/// Correctly distinguishes Script goal vs Module goal, respects string literals,
/// template literals, standard `//` and `/* ... */` comments, and enforces the
/// exact line-start rule for `SingleLineHTMLCloseComment` (`-->`), including
/// `/*\n*/ --> comment` where a multi-line comment containing a LineTerminator
/// enables `-->` on the same line.
#[derive(Debug, Clone)]
pub struct AnnexBHtmlParser {
    is_module: bool,
}

impl AnnexBHtmlParser {
    /// Creates a parser for Script goal (HTML-like comments allowed).
    pub fn script() -> Self {
        Self { is_module: false }
    }

    /// Creates a parser for Module goal (HTML-like comments rejected as syntax errors).
    pub fn module() -> Self {
        Self { is_module: true }
    }

    /// Scans `source` for Annex B HTML-like comments.
    pub fn scan(&self, source: &str) -> HtmlCommentScanResult {
        let bytes = source.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        let mut line = 1usize;
        let mut col = 1usize;
        // True at the start of a line (only whitespace or multi-line comments seen since
        // the last LineTerminator). Also set to true immediately after a `/* ... */`
        // comment that contained at least one LineTerminator.
        let mut allow_html_close = true;

        let mut stripped = String::with_capacity(len);
        let mut comments = Vec::new();
        let mut diagnostics = Vec::new();
        let mut template_brace_stack: Vec<usize> = Vec::new();

        while i < len {
            let ch = source[i..].chars().next().unwrap_or('\0');
            let ch_len = ch.len_utf8();

            // Line terminators reset line state.
            if is_es_line_terminator(ch) {
                stripped.push(ch);
                i += ch_len;
                if ch == '\r' && i < len && bytes[i] == b'\n' {
                    stripped.push('\n');
                    i += 1;
                }
                line += 1;
                col = 1;
                allow_html_close = true;
                continue;
            }

            // Whitespace preserves `allow_html_close`.
            if is_es_whitespace(ch) {
                stripped.push(ch);
                i += ch_len;
                col += 1;
                continue;
            }

            // Single-line `//` comment
            if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
                let start = i;
                while i < len {
                    let c = source[i..].chars().next().unwrap_or('\0');
                    if is_es_line_terminator(c) {
                        break;
                    }
                    i += c.len_utf8();
                    col += 1;
                }
                stripped.push_str(&source[start..i]);
                continue;
            }

            // Multi-line `/* ... */` comment
            if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                let start = i;
                let mut had_line_terminator = false;
                i += 2;
                col += 2;
                while i < len {
                    if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                        i += 2;
                        col += 2;
                        break;
                    }
                    let c = source[i..].chars().next().unwrap_or('\0');
                    let cl = c.len_utf8();
                    if is_es_line_terminator(c) {
                        had_line_terminator = true;
                        i += cl;
                        if c == '\r' && i < len && bytes[i] == b'\n' {
                            i += 1;
                        }
                        line += 1;
                        col = 1;
                    } else {
                        i += cl;
                        col += 1;
                    }
                }
                stripped.push_str(&source[start..i]);
                if had_line_terminator {
                    allow_html_close = true;
                }
                continue;
            }

            // String literals ('...' or "...")
            if bytes[i] == b'\'' || bytes[i] == b'"' {
                let quote = bytes[i];
                let start = i;
                i += 1;
                col += 1;
                while i < len {
                    let c = source[i..].chars().next().unwrap_or('\0');
                    let cl = c.len_utf8();
                    if c == '\\' && i + 1 < len {
                        i += 1;
                        col += 1;
                        let next_c = source[i..].chars().next().unwrap_or('\0');
                        let ncl = next_c.len_utf8();
                        if is_es_line_terminator(next_c) {
                            i += ncl;
                            if next_c == '\r' && i < len && bytes[i] == b'\n' {
                                i += 1;
                            }
                            line += 1;
                            col = 1;
                        } else {
                            i += ncl;
                            col += 1;
                        }
                        continue;
                    }
                    i += cl;
                    col += 1;
                    if c as u32 == quote as u32 {
                        break;
                    }
                    if is_es_line_terminator(c) {
                        line += 1;
                        col = 1;
                        break;
                    }
                }
                stripped.push_str(&source[start..i]);
                allow_html_close = false;
                continue;
            }

            // Template literal start or continuation
            if bytes[i] == b'`' {
                let start = i;
                i += 1;
                col += 1;
                let entered_expr = scan_template_body(source, &mut i, &mut line, &mut col);
                stripped.push_str(&source[start..i]);
                if entered_expr {
                    template_brace_stack.push(0);
                }
                allow_html_close = false;
                continue;
            }

            // Track braces inside template `${ ... }` expressions
            if !template_brace_stack.is_empty() {
                if bytes[i] == b'{' {
                    if let Some(depth) = template_brace_stack.last_mut() {
                        *depth += 1;
                    }
                    stripped.push('{');
                    i += 1;
                    col += 1;
                    allow_html_close = false;
                    continue;
                } else if bytes[i] == b'}' {
                    if let Some(depth) = template_brace_stack.last_mut() {
                        if *depth == 0 {
                            template_brace_stack.pop();
                            let start = i;
                            i += 1;
                            col += 1;
                            let entered_expr =
                                scan_template_body(source, &mut i, &mut line, &mut col);
                            stripped.push_str(&source[start..i]);
                            if entered_expr {
                                template_brace_stack.push(0);
                            }
                            allow_html_close = false;
                            continue;
                        } else {
                            *depth -= 1;
                        }
                    }
                }
            }

            // SingleLineHTMLOpenComment: `<!--`
            if i + 4 <= len && &bytes[i..i + 4] == b"<!--" {
                let start = i;
                let start_col = col;
                while i < len {
                    let c = source[i..].chars().next().unwrap_or('\0');
                    if is_es_line_terminator(c) {
                        break;
                    }
                    i += c.len_utf8();
                    col += 1;
                }
                if self.is_module {
                    diagnostics.push(AnnexBHtmlDiagnostic {
                        line,
                        column: start_col,
                        message: "HTML-like open comment `<!--` is not allowed in ES modules"
                            .to_string(),
                    });
                    stripped.push_str(&source[start..i]);
                } else {
                    comments.push(HtmlCommentSpan {
                        kind: HtmlCommentKind::SingleLineOpen,
                        byte_start: start,
                        byte_end: i,
                        line,
                        column: start_col,
                        text: source[start..i].to_string(),
                    });
                }
                allow_html_close = false;
                continue;
            }

            // SingleLineHTMLCloseComment: `-->`
            if allow_html_close && i + 3 <= len && &bytes[i..i + 3] == b"-->" {
                let start = i;
                let start_col = col;
                while i < len {
                    let c = source[i..].chars().next().unwrap_or('\0');
                    if is_es_line_terminator(c) {
                        break;
                    }
                    i += c.len_utf8();
                    col += 1;
                }
                if self.is_module {
                    diagnostics.push(AnnexBHtmlDiagnostic {
                        line,
                        column: start_col,
                        message: "HTML-like close comment `-->` is not allowed in ES modules"
                            .to_string(),
                    });
                    stripped.push_str(&source[start..i]);
                } else {
                    comments.push(HtmlCommentSpan {
                        kind: HtmlCommentKind::SingleLineClose,
                        byte_start: start,
                        byte_end: i,
                        line,
                        column: start_col,
                        text: source[start..i].to_string(),
                    });
                }
                allow_html_close = false;
                continue;
            }

            // Any other character
            stripped.push(ch);
            i += ch_len;
            col += 1;
            allow_html_close = false;
        }

        HtmlCommentScanResult {
            stripped_source: stripped,
            comments,
            diagnostics,
        }
    }
}

/// Advances through a template literal body until closing `` ` `` or `${`.
/// Returns `true` if `${` was reached, `false` if `` ` `` or EOF was reached.
fn scan_template_body(source: &str, i: &mut usize, line: &mut usize, col: &mut usize) -> bool {
    let bytes = source.as_bytes();
    let len = bytes.len();
    while *i < len {
        let c = source[*i..].chars().next().unwrap_or('\0');
        let cl = c.len_utf8();
        if c == '\\' && *i + 1 < len {
            *i += 1;
            *col += 1;
            let nc = source[*i..].chars().next().unwrap_or('\0');
            let ncl = nc.len_utf8();
            if is_es_line_terminator(nc) {
                *i += ncl;
                if nc == '\r' && *i < len && bytes[*i] == b'\n' {
                    *i += 1;
                }
                *line += 1;
                *col = 1;
            } else {
                *i += ncl;
                *col += 1;
            }
            continue;
        }
        if c == '`' {
            *i += 1;
            *col += 1;
            return false;
        }
        if c == '$' && *i + 1 < len && bytes[*i + 1] == b'{' {
            *i += 2;
            *col += 2;
            return true;
        }
        if is_es_line_terminator(c) {
            *i += cl;
            if c == '\r' && *i < len && bytes[*i] == b'\n' {
                *i += 1;
            }
            *line += 1;
            *col = 1;
        } else {
            *i += cl;
            *col += 1;
        }
    }
    false
}

/// Error returned by `OctalEscapeDecoder`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OctalDecodeError {
    LegacyOctalInStrictMode { offset: usize, sequence: String },
    LegacyOctalInTemplate { offset: usize, sequence: String },
    NonOctalDecimalEscapeInStrictMode { offset: usize, digit: char },
    NonOctalDecimalEscapeInTemplate { offset: usize, digit: char },
    InvalidHexEscape { offset: usize },
    InvalidUnicodeEscape { offset: usize },
    InvalidNumericLiteral { text: String },
}

impl fmt::Display for OctalDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LegacyOctalInStrictMode { offset, sequence } => {
                write!(f, "Legacy octal escape `\\{sequence}` not allowed in strict mode at offset {offset}")
            }
            Self::LegacyOctalInTemplate { offset, sequence } => {
                write!(f, "Legacy octal escape `\\{sequence}` not allowed in template literal at offset {offset}")
            }
            Self::NonOctalDecimalEscapeInStrictMode { offset, digit } => {
                write!(f, "Non-octal decimal escape `\\{digit}` not allowed in strict mode at offset {offset}")
            }
            Self::NonOctalDecimalEscapeInTemplate { offset, digit } => {
                write!(f, "Non-octal decimal escape `\\{digit}` not allowed in template literal at offset {offset}")
            }
            Self::InvalidHexEscape { offset } => {
                write!(f, "Invalid hexadecimal escape sequence at offset {offset}")
            }
            Self::InvalidUnicodeEscape { offset } => {
                write!(f, "Invalid Unicode escape sequence at offset {offset}")
            }
            Self::InvalidNumericLiteral { text } => {
                write!(f, "Invalid legacy octal or decimal numeric literal `{text}`")
            }
        }
    }
}

/// Context for decoding string / template escape sequences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscapeContext {
    SloppyString,
    StrictString,
    TemplateLiteral,
    TaggedTemplateRaw,
}

/// Result of decoding a legacy numeric literal (`077`, `089`, `0o77`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LegacyNumericResult {
    /// Standard octal `0o...` or decimal.
    Standard(f64),
    /// Annex B legacy octal integer literal (e.g., `0755` -> `493.0`).
    LegacyOctal(f64),
    /// Annex B non-octal decimal integer literal (e.g., `089` -> `89.0`).
    NonOctalDecimal(f64),
}

/// ES2025 Annex B §B.1.2 Legacy Octal Escape Sequences & Numeric Literals Decoder.
pub struct OctalEscapeDecoder;

impl OctalEscapeDecoder {
    /// Decodes the body of a JS string literal (without surrounding quotes) under `ctx`.
    ///
    /// Implements exact Annex B §B.1.2 rules for:
    /// - `\0` (allowed everywhere if NOT followed by an ASCII decimal digit)
    /// - `\0` followed by `0..7` (legacy octal escape) or `8..9` (legacy octal `\0` + literal digit)
    /// - `\1`..`\3` followed by up to 2 octal digits (`0..=255`, i.e., `\000`..`\377`)
    /// - `\4`..`\7` followed by up to 1 octal digit (`0..=63`)
    /// - `\8` and `\9` (`NonOctalDecimalEscapeSequence`: `'8'`/`'9'` in sloppy string, error in strict/template)
    /// - Standard escapes (`\n`, `\r`, `\t`, `\b`, `\f`, `\v`, `\\`, `\'`, `\"`, `\xHH`, `\uHHHH`, `\u{...}`, line continuations).
    pub fn decode_string_body(
        raw: &str,
        ctx: EscapeContext,
    ) -> Result<String, OctalDecodeError> {
        let bytes = raw.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        let mut out = String::with_capacity(len);

        while i < len {
            let ch = raw[i..].chars().next().unwrap_or('\0');
            if ch != '\\' {
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }

            let esc_start = i;
            i += 1;
            if i >= len {
                out.push('\\');
                break;
            }

            let next = raw[i..].chars().next().unwrap_or('\0');
            let next_len = next.len_utf8();

            // Line continuation
            if is_es_line_terminator(next) {
                i += next_len;
                if next == '\r' && i < len && bytes[i] == b'\n' {
                    i += 1;
                }
                continue;
            }

            match next {
                'n' => {
                    out.push('\n');
                    i += 1;
                }
                'r' => {
                    out.push('\r');
                    i += 1;
                }
                't' => {
                    out.push('\t');
                    i += 1;
                }
                'b' => {
                    out.push('\u{0008}');
                    i += 1;
                }
                'f' => {
                    out.push('\u{000C}');
                    i += 1;
                }
                'v' => {
                    out.push('\u{000B}');
                    i += 1;
                }
                '\\' | '\'' | '"' => {
                    out.push(next);
                    i += 1;
                }
                'x' => {
                    i += 1;
                    if i + 2 > len {
                        return Err(OctalDecodeError::InvalidHexEscape { offset: esc_start });
                    }
                    let h0 = hex_val_u16(bytes[i] as u16)
                        .ok_or(OctalDecodeError::InvalidHexEscape { offset: esc_start })?;
                    let h1 = hex_val_u16(bytes[i + 1] as u16)
                        .ok_or(OctalDecodeError::InvalidHexEscape { offset: esc_start })?;
                    let val = ((h0 << 4) | h1) as u32;
                    if let Some(c) = char::from_u32(val) {
                        out.push(c);
                    }
                    i += 2;
                }
                'u' => {
                    i += 1;
                    if i < len && bytes[i] == b'{' {
                        i += 1;
                        let mut cp = 0u32;
                        let mut digits = 0usize;
                        while i < len && bytes[i] != b'}' {
                            let h = hex_val_u16(bytes[i] as u16).ok_or(
                                OctalDecodeError::InvalidUnicodeEscape { offset: esc_start },
                            )?;
                            cp = cp.saturating_mul(16).saturating_add(h as u32);
                            if cp > 0x10FFFF {
                                return Err(OctalDecodeError::InvalidUnicodeEscape {
                                    offset: esc_start,
                                });
                            }
                            digits += 1;
                            i += 1;
                        }
                        if digits == 0 || i >= len || bytes[i] != b'}' {
                            return Err(OctalDecodeError::InvalidUnicodeEscape {
                                offset: esc_start,
                            });
                        }
                        i += 1; // skip '}'
                        let c = char::from_u32(cp).ok_or(
                            OctalDecodeError::InvalidUnicodeEscape { offset: esc_start },
                        )?;
                        out.push(c);
                    } else {
                        if i + 4 > len {
                            return Err(OctalDecodeError::InvalidUnicodeEscape {
                                offset: esc_start,
                            });
                        }
                        let mut cp = 0u32;
                        for k in 0..4 {
                            let h = hex_val_u16(bytes[i + k] as u16).ok_or(
                                OctalDecodeError::InvalidUnicodeEscape { offset: esc_start },
                            )?;
                            cp = (cp << 4) | (h as u32);
                        }
                        i += 4;
                        let c = char::from_u32(cp).unwrap_or('\u{FFFD}');
                        out.push(c);
                    }
                }
                '0' => {
                    // Check if followed by an ASCII decimal digit.
                    let after_zero = if i + 1 < len { Some(bytes[i + 1]) } else { None };
                    match after_zero {
                        None => {
                            out.push('\0');
                            i += 1;
                        }
                        Some(b) if !b.is_ascii_digit() => {
                            out.push('\0');
                            i += 1;
                        }
                        Some(b) if (b'0'..=b'7').contains(&b) => {
                            let seq_start = i;
                            let mut val = 0u32;
                            let mut count = 0;
                            while i < len && count < 3 && (b'0'..=b'7').contains(&bytes[i]) {
                                val = val * 8 + (bytes[i] - b'0') as u32;
                                i += 1;
                                count += 1;
                            }
                            let seq = raw[seq_start..i].to_string();
                            match ctx {
                                EscapeContext::StrictString => {
                                    return Err(OctalDecodeError::LegacyOctalInStrictMode {
                                        offset: esc_start,
                                        sequence: seq,
                                    });
                                }
                                EscapeContext::TemplateLiteral => {
                                    return Err(OctalDecodeError::LegacyOctalInTemplate {
                                        offset: esc_start,
                                        sequence: seq,
                                    });
                                }
                                EscapeContext::SloppyString | EscapeContext::TaggedTemplateRaw => {
                                    if let Some(c) = char::from_u32(val) {
                                        out.push(c);
                                    }
                                }
                            }
                        }
                        Some(_) => {
                            // `\0` followed by `8` or `9`: in strict/template this is an error
                            // because `\0` cannot be followed by any DecimalDigit.
                            let seq = "0".to_string();
                            match ctx {
                                EscapeContext::StrictString => {
                                    return Err(OctalDecodeError::LegacyOctalInStrictMode {
                                        offset: esc_start,
                                        sequence: seq,
                                    });
                                }
                                EscapeContext::TemplateLiteral => {
                                    return Err(OctalDecodeError::LegacyOctalInTemplate {
                                        offset: esc_start,
                                        sequence: seq,
                                    });
                                }
                                EscapeContext::SloppyString | EscapeContext::TaggedTemplateRaw => {
                                    out.push('\0');
                                    i += 1;
                                }
                            }
                        }
                    }
                }
                '1'..='7' => {
                    let seq_start = i;
                    let first = bytes[i] - b'0';
                    let max_digits = if first <= 3 { 3 } else { 2 };
                    let mut val = first as u32;
                    i += 1;
                    let mut count = 1;
                    while i < len && count < max_digits && (b'0'..=b'7').contains(&bytes[i]) {
                        val = val * 8 + (bytes[i] - b'0') as u32;
                        i += 1;
                        count += 1;
                    }
                    let seq = raw[seq_start..i].to_string();
                    match ctx {
                        EscapeContext::StrictString => {
                            return Err(OctalDecodeError::LegacyOctalInStrictMode {
                                offset: esc_start,
                                sequence: seq,
                            });
                        }
                        EscapeContext::TemplateLiteral => {
                            return Err(OctalDecodeError::LegacyOctalInTemplate {
                                offset: esc_start,
                                sequence: seq,
                            });
                        }
                        EscapeContext::SloppyString | EscapeContext::TaggedTemplateRaw => {
                            if let Some(c) = char::from_u32(val) {
                                out.push(c);
                            }
                        }
                    }
                }
                '8' | '9' => match ctx {
                    EscapeContext::StrictString => {
                        return Err(OctalDecodeError::NonOctalDecimalEscapeInStrictMode {
                            offset: esc_start,
                            digit: next,
                        });
                    }
                    EscapeContext::TemplateLiteral => {
                        return Err(OctalDecodeError::NonOctalDecimalEscapeInTemplate {
                            offset: esc_start,
                            digit: next,
                        });
                    }
                    EscapeContext::SloppyString | EscapeContext::TaggedTemplateRaw => {
                        out.push(next);
                        i += 1;
                    }
                },
                other => {
                    out.push(other);
                    i += next_len;
                }
            }
        }

        Ok(out)
    }

    /// Parses a numeric integer literal with Annex B §B.1.1 legacy octal (`0755`) and
    /// non-octal decimal (`089`) support.
    pub fn parse_numeric_literal(
        text: &str,
        strict: bool,
    ) -> Result<LegacyNumericResult, OctalDecodeError> {
        if text.is_empty() {
            return Err(OctalDecodeError::InvalidNumericLiteral {
                text: text.to_string(),
            });
        }
        // Standard `0o...` / `0O...`
        if let Some(rest) = text.strip_prefix("0o").or_else(|| text.strip_prefix("0O")) {
            if rest.is_empty() || !rest.bytes().all(|b| (b'0'..=b'7').contains(&b) || b == b'_') {
                return Err(OctalDecodeError::InvalidNumericLiteral {
                    text: text.to_string(),
                });
            }
            let cleaned: String = rest.chars().filter(|&c| c != '_').collect();
            let val = u64::from_str_radix(&cleaned, 8).map_err(|_| {
                OctalDecodeError::InvalidNumericLiteral {
                    text: text.to_string(),
                }
            })?;
            return Ok(LegacyNumericResult::Standard(val as f64));
        }

        // Leading zero followed by digits: LegacyOctalIntegerLiteral or NonOctalDecimalIntegerLiteral
        if text.len() > 1 && text.starts_with('0') && text.bytes().all(|b| b.is_ascii_digit()) {
            if strict {
                return Err(OctalDecodeError::LegacyOctalInStrictMode {
                    offset: 0,
                    sequence: text.to_string(),
                });
            }
            let is_pure_octal = text.bytes().all(|b| (b'0'..=b'7').contains(&b));
            if is_pure_octal {
                let mut acc = 0.0_f64;
                for b in text.bytes().skip(1) {
                    acc = acc * 8.0 + (b - b'0') as f64;
                }
                return Ok(LegacyNumericResult::LegacyOctal(acc));
            } else {
                let val: f64 = text.parse().map_err(|_| {
                    OctalDecodeError::InvalidNumericLiteral {
                        text: text.to_string(),
                    }
                })?;
                return Ok(LegacyNumericResult::NonOctalDecimal(val));
            }
        }

        let val: f64 = text.parse().map_err(|_| {
            OctalDecodeError::InvalidNumericLiteral {
                text: text.to_string(),
            }
        })?;
        Ok(LegacyNumericResult::Standard(val))
    }
}

/// ES2025 Annex B §B.2.3 Legacy `Date.prototype` Year & GMT methods.
///
/// Implements exact ECMAScript calendar arithmetic (`MakeDay`, `MakeDate`, `TimeClip`,
/// `YearFromTime`, `MonthFromTime`, `DateFromTime`, `WeekDay`) without OS timezone dependencies.
pub struct AnnexBDateYear;

/// Milliseconds per day (`86_400_000`).
pub const MS_PER_DAY: f64 = 86_400_000.0;
/// Maximum valid ECMAScript Date time value (`8.64e15` ms = ±100,000,000 days from epoch).
pub const MAX_ES_TIME_MS: f64 = 8.64e15;

impl AnnexBDateYear {
    /// ES2025 §21.4.1.15 `TimeClip(time)`.
    pub fn time_clip(time: f64) -> f64 {
        if !time.is_finite() || time.abs() > MAX_ES_TIME_MS {
            return f64::NAN;
        }
        let clipped = time.trunc();
        if clipped == 0.0 {
            0.0 // canonical +0.0
        } else {
            clipped
        }
    }

    /// Converts a Gregorian `(year, month_0_to_11, day_1_based)` to days since 1970-01-01
    /// using exact Howard Hinnant civil-calendar arithmetic.
    pub fn days_from_civil(year: i64, month_zero_based: i64, day_one_based: i64) -> i64 {
        let total_months = year * 12 + month_zero_based;
        let adj_year = total_months.div_euclid(12);
        let adj_month = total_months.rem_euclid(12) + 1; // 1..=12

        let y = if adj_month <= 2 { adj_year - 1 } else { adj_year };
        let era = y.div_euclid(400);
        let yoe = y - era * 400; // 0..=399
        let m_prime = if adj_month > 2 {
            adj_month - 3
        } else {
            adj_month + 9
        }; // 0..=11
        let doy = (153 * m_prime + 2) / 5 + (day_one_based - 1); // 0..=365
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // 0..=146096
        era * 146_097 + doe - 719_468
    }

    /// Converts days since 1970-01-01 back to `(year, month_0_to_11, day_1_to_31)`.
    pub fn civil_from_days(days: i64) -> (i64, u8, u8) {
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097; // 0..=146096
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // 0..=399
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // 0..=365
        let mp = (5 * doy + 2) / 153; // 0..=11
        let d = doy - (153 * mp + 2) / 5 + 1; // 1..=31
        let m = if mp < 10 { mp + 3 } else { mp - 9 }; // 1..=12
        let year = if m <= 2 { y + 1 } else { y };
        (year, (m - 1) as u8, d as u8)
    }

    /// ES2025 §B.2.3.1 `Date.prototype.getYear()` (UTC basis; caller may add local offset).
    ///
    /// Returns `YearFromTime(t) - 1900`, or `NaN` if `time_ms` is `NaN`.
    pub fn get_year(time_ms: f64) -> f64 {
        if !time_ms.is_finite() {
            return f64::NAN;
        }
        let days = (time_ms / MS_PER_DAY).floor() as i64;
        let (year, _, _) = Self::civil_from_days(days);
        (year - 1900) as f64
    }

    /// ES2025 §B.2.3.2 `Date.prototype.setYear(year)` (UTC basis).
    ///
    /// - If `time_ms` is `NaN`, treats current time as `+0.0` (1970-01-01T00:00:00.000Z).
    /// - If `year` is `NaN`, returns `NaN`.
    /// - If `0 <= ToIntegerOrInfinity(year) <= 99`, uses `1900 + year`; otherwise uses `year`.
    pub fn set_year(time_ms: f64, year: f64) -> f64 {
        let base_t = if time_ms.is_nan() { 0.0 } else { time_ms };
        if year.is_nan() {
            return f64::NAN;
        }
        if year.is_infinite() {
            return f64::NAN;
        }
        let y_int = year.trunc() as i64;
        let full_year = if (0..=99).contains(&y_int) {
            1900 + y_int
        } else {
            y_int
        };

        let days = (base_t / MS_PER_DAY).floor() as i64;
        let time_within_day = base_t - (days as f64) * MS_PER_DAY;
        let (_, month, day) = Self::civil_from_days(days);
        let new_days = Self::days_from_civil(full_year, month as i64, day as i64);
        Self::time_clip((new_days as f64) * MS_PER_DAY + time_within_day)
    }

    /// ES2025 §B.2.3.3 `Date.prototype.toGMTString()` (identical to `toUTCString()`).
    pub fn to_gmt_string(time_ms: f64) -> String {
        const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];

        let clipped = Self::time_clip(time_ms);
        if clipped.is_nan() {
            return "Invalid Date".to_string();
        }
        let days = (clipped / MS_PER_DAY).floor() as i64;
        let mut rem_ms = (clipped - (days as f64) * MS_PER_DAY) as i64;
        if rem_ms < 0 {
            rem_ms += 86_400_000;
        }
        let hour = (rem_ms / 3_600_000) % 24;
        let minute = (rem_ms / 60_000) % 60;
        let second = (rem_ms / 1_000) % 60;

        // 1970-01-01 was Thursday (index 4).
        let weekday = (days + 4).rem_euclid(7) as usize;
        let (year, month, day) = Self::civil_from_days(days);

        let year_str = if year < 0 {
            format!("-{:04}", year.unsigned_abs())
        } else {
            format!("{year:04}")
        };

        format!(
            "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
            WEEKDAYS[weekday], day, MONTHS[month as usize], year_str, hour, minute, second
        )
    }
}

/// Scope kind for ES2025 Annex B §B.3.3 block-level function hoisting analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoistScopeKind {
    Global,
    Function,
    Block,
    Switch,
    /// `catch (e) { ... }` with a simple identifier catch parameter.
    SimpleCatch,
    /// `catch ({ a, b }) { ... }` with a destructuring catch parameter.
    DestructuredCatch,
}

/// A function declaration nested inside a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockFunctionDecl {
    pub name: String,
    pub block_id: usize,
    /// Unique identifier for the function object created when the block is evaluated.
    pub fn_tag: String,
}

/// A scope node in the scope tree analyzed by `BlockLevelFunctionHoister`.
#[derive(Debug, Clone)]
pub struct HoistScopeNode {
    pub id: usize,
    pub parent: Option<usize>,
    pub kind: HoistScopeKind,
    pub strict: bool,
    /// Lexical (`let`, `const`, `class`) bindings declared directly in this scope.
    pub lexical_names: BTreeSet<String>,
    /// `var` bindings declared directly in this scope (only relevant for Function/Global).
    pub var_names: BTreeSet<String>,
    /// Parameter names (for Function or SimpleCatch / DestructuredCatch).
    pub param_names: BTreeSet<String>,
    /// Function declarations directly inside this scope.
    pub func_decls: Vec<BlockFunctionDecl>,
}

/// Decision made by Annex B §B.3.3 for a block-level function declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnnexBHoistDecision {
    /// Hoist a `var` binding initialized to `undefined` in the enclosing var-scope,
    /// and assign the block's function value to that `var` binding when execution reaches
    /// the function declaration inside the block.
    HoistAndAssignOnExecution {
        name: String,
        target_var_scope_id: usize,
        source_block_id: usize,
        fn_tag: String,
    },
    /// Suppressed because the enclosing scope or block is in strict mode.
    SuppressedStrictMode {
        name: String,
        source_block_id: usize,
    },
    /// Suppressed because an intervening lexical (`let`/`const`/`class`) or destructured
    /// catch parameter shadows the name (§B.3.3.1 step 1.b.ii).
    SuppressedLexicalConflict {
        name: String,
        source_block_id: usize,
        conflicting_scope_id: usize,
    },
    /// Suppressed because a function parameter has the same name and would conflict
    /// (note: in §B.3.3.1, a simple parameter still allows assignment if not lexical,
    /// whereas a default/destructured parameter or `arguments` can suppress).
    SuppressedParameterConflict {
        name: String,
        source_block_id: usize,
    },
}

/// Complete hoisting plan computed by `BlockLevelFunctionHoister`.
#[derive(Debug, Clone)]
pub struct BlockHoistPlan {
    pub decisions: Vec<AnnexBHoistDecision>,
    /// Names that should be pre-bound as `undefined` in each var-scope before execution.
    pub var_prebindings: BTreeMap<usize, BTreeSet<String>>,
}

/// Runtime state simulator for verifying Annex B §B.3.3 block-level function hoisting.
#[derive(Debug, Clone)]
pub struct BlockHoistRuntime {
    pub var_env: BTreeMap<String, Option<String>>,
    pub block_envs: BTreeMap<usize, BTreeMap<String, String>>,
    plan: BlockHoistPlan,
}

impl BlockHoistRuntime {
    /// Creates a runtime initialized with the pre-bindings from `plan` for `var_scope_id`.
    pub fn new(plan: BlockHoistPlan, var_scope_id: usize) -> Self {
        let mut var_env = BTreeMap::new();
        if let Some(names) = plan.var_prebindings.get(&var_scope_id) {
            for name in names {
                var_env.insert(name.clone(), None); // initialized to `undefined`
            }
        }
        Self {
            var_env,
            block_envs: BTreeMap::new(),
            plan,
        }
    }

    /// Simulates entering `block_id` and evaluating its hoisted block-level function declarations.
    pub fn enter_block(&mut self, block_id: usize, decls: &[BlockFunctionDecl]) {
        let entry = self.block_envs.entry(block_id).or_default();
        for d in decls {
            entry.insert(d.name.clone(), d.fn_tag.clone());
        }
    }

    /// Simulates execution reaching `function <name>() {}` inside `block_id`.
    /// Updates the enclosing `var` binding if and only if Annex B §B.3.3 approved it.
    pub fn execute_function_declaration(&mut self, block_id: usize, name: &str) {
        let fn_tag = self
            .block_envs
            .get(&block_id)
            .and_then(|m| m.get(name))
            .cloned();
        if let Some(tag) = fn_tag {
            for dec in &self.plan.decisions {
                if let AnnexBHoistDecision::HoistAndAssignOnExecution {
                    name: d_name,
                    source_block_id,
                    ..
                } = dec
                {
                    if *source_block_id == block_id && d_name == name {
                        self.var_env.insert(name.to_string(), Some(tag.clone()));
                    }
                }
            }
        }
    }

    /// Reads the current value of `name` in the enclosing var-scope (`None` = `undefined`).
    pub fn read_var(&self, name: &str) -> Option<&Option<String>> {
        self.var_env.get(name)
    }
}

/// ES2025 Annex B §B.3.3 Block-Level Function Declaration Hoisting Analyzer.
pub struct BlockLevelFunctionHoister {
    scopes: Vec<HoistScopeNode>,
}

impl BlockLevelFunctionHoister {
    /// Creates an empty hoister.
    pub fn new() -> Self {
        Self { scopes: Vec::new() }
    }

    /// Adds a scope node and returns its assigned `id`.
    pub fn add_scope(
        &mut self,
        parent: Option<usize>,
        kind: HoistScopeKind,
        strict: bool,
    ) -> usize {
        let id = self.scopes.len();
        let inherited_strict = strict
            || parent
                .and_then(|p| self.scopes.get(p))
                .is_some_and(|s| s.strict);
        self.scopes.push(HoistScopeNode {
            id,
            parent,
            kind,
            strict: inherited_strict,
            lexical_names: BTreeSet::new(),
            var_names: BTreeSet::new(),
            param_names: BTreeSet::new(),
            func_decls: Vec::new(),
        });
        id
    }

    /// Declares a lexical (`let`/`const`/`class`) binding in `scope_id`.
    pub fn add_lexical(&mut self, scope_id: usize, name: impl Into<String>) {
        if let Some(s) = self.scopes.get_mut(scope_id) {
            s.lexical_names.insert(name.into());
        }
    }

    /// Declares a `var` binding in `scope_id`.
    pub fn add_var(&mut self, scope_id: usize, name: impl Into<String>) {
        if let Some(s) = self.scopes.get_mut(scope_id) {
            s.var_names.insert(name.into());
        }
    }

    /// Declares a parameter (function parameter or catch parameter) in `scope_id`.
    pub fn add_param(&mut self, scope_id: usize, name: impl Into<String>) {
        if let Some(s) = self.scopes.get_mut(scope_id) {
            s.param_names.insert(name.into());
        }
    }

    /// Registers a block-level function declaration in `block_id`.
    pub fn add_block_function(
        &mut self,
        block_id: usize,
        name: impl Into<String>,
        fn_tag: impl Into<String>,
    ) {
        if let Some(s) = self.scopes.get_mut(block_id) {
            s.func_decls.push(BlockFunctionDecl {
                name: name.into(),
                block_id,
                fn_tag: fn_tag.into(),
            });
        }
    }

    /// Runs the Annex B §B.3.3.1 / §B.3.3.2 analysis across all registered scopes.
    pub fn analyze(&self) -> BlockHoistPlan {
        let mut decisions = Vec::new();
        let mut var_prebindings: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();

        for scope in &self.scopes {
            if matches!(scope.kind, HoistScopeKind::Global | HoistScopeKind::Function) {
                continue;
            }
            for decl in &scope.func_decls {
                if scope.strict {
                    decisions.push(AnnexBHoistDecision::SuppressedStrictMode {
                        name: decl.name.clone(),
                        source_block_id: scope.id,
                    });
                    continue;
                }

                // Walk upward to the nearest enclosing Function or Global scope,
                // checking for intervening lexical conflicts.
                let mut cur = Some(scope.id);
                let mut conflict: Option<AnnexBHoistDecision> = None;
                let mut target_var_scope: Option<usize> = None;

                while let Some(sid) = cur {
                    let node = &self.scopes[sid];
                    match node.kind {
                        HoistScopeKind::Global | HoistScopeKind::Function => {
                            if node.strict {
                                conflict = Some(AnnexBHoistDecision::SuppressedStrictMode {
                                    name: decl.name.clone(),
                                    source_block_id: scope.id,
                                });
                            } else if node.lexical_names.contains(&decl.name) {
                                conflict = Some(AnnexBHoistDecision::SuppressedLexicalConflict {
                                    name: decl.name.clone(),
                                    source_block_id: scope.id,
                                    conflicting_scope_id: sid,
                                });
                            } else if node.kind == HoistScopeKind::Function
                                && node.param_names.contains(&decl.name)
                            {
                                // §B.3.3.1: parameter name prevents re-declaring a new var binding
                                // when it conflicts with parameter lexical scope.
                                conflict = Some(AnnexBHoistDecision::SuppressedParameterConflict {
                                    name: decl.name.clone(),
                                    source_block_id: scope.id,
                                });
                            } else {
                                target_var_scope = Some(sid);
                            }
                            break;
                        }
                        HoistScopeKind::SimpleCatch => {
                            // §B.3.5: A simple catch parameter `catch (e)` does NOT cause a
                            // conflict with a `var` binding of the same name; however, a lexical
                            // binding inside the catch block DOES conflict.
                            if node.lexical_names.contains(&decl.name) {
                                conflict = Some(AnnexBHoistDecision::SuppressedLexicalConflict {
                                    name: decl.name.clone(),
                                    source_block_id: scope.id,
                                    conflicting_scope_id: sid,
                                });
                                break;
                            }
                        }
                        HoistScopeKind::DestructuredCatch => {
                            if node.lexical_names.contains(&decl.name)
                                || node.param_names.contains(&decl.name)
                            {
                                conflict = Some(AnnexBHoistDecision::SuppressedLexicalConflict {
                                    name: decl.name.clone(),
                                    source_block_id: scope.id,
                                    conflicting_scope_id: sid,
                                });
                                break;
                            }
                        }
                        HoistScopeKind::Block | HoistScopeKind::Switch => {
                            if node.lexical_names.contains(&decl.name) {
                                conflict = Some(AnnexBHoistDecision::SuppressedLexicalConflict {
                                    name: decl.name.clone(),
                                    source_block_id: scope.id,
                                    conflicting_scope_id: sid,
                                });
                                break;
                            }
                        }
                    }
                    cur = node.parent;
                }

                if let Some(c) = conflict {
                    decisions.push(c);
                } else if let Some(target_id) = target_var_scope {
                    var_prebindings
                        .entry(target_id)
                        .or_default()
                        .insert(decl.name.clone());
                    decisions.push(AnnexBHoistDecision::HoistAndAssignOnExecution {
                        name: decl.name.clone(),
                        target_var_scope_id: target_id,
                        source_block_id: scope.id,
                        fn_tag: decl.fn_tag.clone(),
                    });
                }
            }
        }

        BlockHoistPlan {
            decisions,
            var_prebindings,
        }
    }
}

impl Default for BlockLevelFunctionHoister {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// E-14: IEEE 754-2008 Binary16 (`Float16`, `Math.f16round`, `Float16ArrayBuffer`)
// ============================================================================

/// IEEE 754-2008 binary16 floating-point value represented by its raw 16-bit encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Float16(pub u16);

/// Classification of an IEEE 754-2008 binary16 value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Float16Category {
    Nan,
    Infinite,
    Zero,
    Subnormal,
    Normal,
}

/// Byte order for `Float16ArrayBuffer` and `DataViewFloat16`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endianness {
    Little,
    Big,
}

impl Float16 {
    /// Positive zero (`+0.0`, `0x0000`).
    pub const ZERO: Self = Self(0x0000);
    /// Negative zero (`-0.0`, `0x8000`).
    pub const NEG_ZERO: Self = Self(0x8000);
    /// Positive one (`1.0`, `0x3C00`).
    pub const ONE: Self = Self(0x3C00);
    /// Negative one (`-1.0`, `0xBC00`).
    pub const NEG_ONE: Self = Self(0xBC00);
    /// Smallest positive subnormal (`2^-24 = 5.960464477539063e-8`, `0x0001`).
    pub const MIN_POSITIVE_SUBNORMAL: Self = Self(0x0001);
    /// Largest positive subnormal (`(2^10 - 1) * 2^-24 = 6.097555160522461e-5`, `0x03FF`).
    pub const MAX_SUBNORMAL: Self = Self(0x03FF);
    /// Smallest positive normal (`2^-14 = 6.103515625e-5`, `0x0400`).
    pub const MIN_POSITIVE_NORMAL: Self = Self(0x0400);
    /// Largest finite binary16 value (`65504.0`, `0x7BFF`).
    pub const MAX_VALUE: Self = Self(0x7BFF);
    /// Most negative finite binary16 value (`-65504.0`, `0xFBFF`).
    pub const MIN_VALUE: Self = Self(0xFBFF);
    /// Positive infinity (`+Infinity`, `0x7C00`).
    pub const INFINITY: Self = Self(0x7C00);
    /// Negative infinity (`-Infinity`, `0xFC00`).
    pub const NEG_INFINITY: Self = Self(0xFC00);
    /// Canonical quiet NaN (`0x7E00`).
    pub const CANONICAL_NAN: Self = Self(0x7E00);
    /// Machine epsilon (`2^-10 = 0.0009765625`, `0x1400`).
    pub const EPSILON: Self = Self(0x1400);

    /// Constructs a `Float16` from its raw 16-bit IEEE 754 binary16 bit pattern.
    pub const fn from_bits(bits: u16) -> Self {
        Self(bits)
    }

    /// Returns the raw 16-bit IEEE 754 binary16 bit pattern.
    pub const fn to_bits(self) -> u16 {
        self.0
    }

    /// Converts an `f64` to `Float16` using exact single-rounding IEEE 754 round-to-nearest-ties-to-even.
    pub fn from_f64(value: f64) -> Self {
        Self(f64_to_f16_bits(value))
    }

    /// Converts this `Float16` to an exact `f64`.
    pub fn to_f64(self) -> f64 {
        f16_bits_to_f64(self.0)
    }

    /// Converts an `f32` to `Float16` using exact round-to-nearest-ties-to-even.
    pub fn from_f32(value: f32) -> Self {
        Self(f32_to_f16_bits(value))
    }

    /// Converts this `Float16` to an exact `f32`.
    pub fn to_f32(self) -> f32 {
        f16_bits_to_f32(self.0)
    }

    /// Returns the sign bit (`true` if negative, including `-0.0` and `-NaN`).
    pub const fn is_sign_negative(self) -> bool {
        (self.0 & 0x8000) != 0
    }

    /// Returns `true` if the sign bit is clear.
    pub const fn is_sign_positive(self) -> bool {
        (self.0 & 0x8000) == 0
    }

    /// Returns `true` if this value is NaN (quiet or signaling).
    pub const fn is_nan(self) -> bool {
        (self.0 & 0x7FFF) > 0x7C00
    }

    /// Returns `true` if this value is `+Infinity` or `-Infinity`.
    pub const fn is_infinite(self) -> bool {
        (self.0 & 0x7FFF) == 0x7C00
    }

    /// Returns `true` if this value is neither infinite nor NaN.
    pub const fn is_finite(self) -> bool {
        (self.0 & 0x7C00) != 0x7C00
    }

    /// Returns `true` if this value is `+0.0` or `-0.0`.
    pub const fn is_zero(self) -> bool {
        (self.0 & 0x7FFF) == 0
    }

    /// Returns `true` if this value is subnormal (exponent == 0, mantissa != 0).
    pub const fn is_subnormal(self) -> bool {
        (self.0 & 0x7C00) == 0 && (self.0 & 0x03FF) != 0
    }

    /// Returns `true` if this value is a normal finite non-zero number.
    pub const fn is_normal(self) -> bool {
        let exp = self.0 & 0x7C00;
        exp != 0 && exp != 0x7C00
    }

    /// Returns the IEEE 754 classification of this binary16 value.
    pub const fn classify(self) -> Float16Category {
        let abs_bits = self.0 & 0x7FFF;
        if abs_bits == 0 {
            Float16Category::Zero
        } else if abs_bits < 0x0400 {
            Float16Category::Subnormal
        } else if abs_bits < 0x7C00 {
            Float16Category::Normal
        } else if abs_bits == 0x7C00 {
            Float16Category::Infinite
        } else {
            Float16Category::Nan
        }
    }

    /// Exact negation (flips the sign bit, preserving payload).
    pub const fn neg(self) -> Self {
        Self(self.0 ^ 0x8000)
    }

    /// Exact absolute value (clears the sign bit).
    pub const fn abs(self) -> Self {
        Self(self.0 & 0x7FFF)
    }

    /// IEEE 754 binary16 addition (computed exactly in binary64, single-rounded to binary16).
    pub fn add(self, rhs: Self) -> Self {
        Self::from_f64(self.to_f64() + rhs.to_f64())
    }

    /// IEEE 754 binary16 subtraction.
    pub fn sub(self, rhs: Self) -> Self {
        Self::from_f64(self.to_f64() - rhs.to_f64())
    }

    /// IEEE 754 binary16 multiplication.
    pub fn mul(self, rhs: Self) -> Self {
        Self::from_f64(self.to_f64() * rhs.to_f64())
    }

    /// IEEE 754 binary16 division.
    pub fn div(self, rhs: Self) -> Self {
        Self::from_f64(self.to_f64() / rhs.to_f64())
    }

    /// IEEE 754 binary16 square root.
    pub fn sqrt(self) -> Self {
        Self::from_f64(self.to_f64().sqrt())
    }

    /// Fused multiply-add (`self * a + b`) with exact intermediate precision in `f64`.
    pub fn mul_add(self, a: Self, b: Self) -> Self {
        Self::from_f64(self.to_f64().mul_add(a.to_f64(), b.to_f64()))
    }

    /// Returns the least representable `Float16` strictly greater than `self`.
    pub const fn next_up(self) -> Self {
        if self.is_nan() || self.0 == Self::INFINITY.0 {
            return self;
        }
        if self.is_zero() {
            return Self::MIN_POSITIVE_SUBNORMAL;
        }
        if self.is_sign_positive() {
            Self(self.0 + 1)
        } else {
            Self(self.0 - 1)
        }
    }

    /// Returns the greatest representable `Float16` strictly less than `self`.
    pub const fn next_down(self) -> Self {
        if self.is_nan() || self.0 == Self::NEG_INFINITY.0 {
            return self;
        }
        if self.is_zero() {
            return Self(0x8001); // -MIN_POSITIVE_SUBNORMAL
        }
        if self.is_sign_negative() {
            Self(self.0 + 1)
        } else {
            Self(self.0 - 1)
        }
    }

    /// ECMAScript `TypedArray.prototype.sort` numeric ordering:
    /// `-Infinity < ... < -0.0 < +0.0 < ... < +Infinity < NaN`.
    pub fn es_typed_array_cmp(self, other: Self) -> std::cmp::Ordering {
        let a_nan = self.is_nan();
        let b_nan = other.is_nan();
        match (a_nan, b_nan) {
            (true, true) => std::cmp::Ordering::Equal,
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            (false, false) => {
                if self.is_zero() && other.is_zero() {
                    match (self.is_sign_negative(), other.is_sign_negative()) {
                        (true, false) => std::cmp::Ordering::Less,
                        (false, true) => std::cmp::Ordering::Greater,
                        _ => std::cmp::Ordering::Equal,
                    }
                } else {
                    self.to_f64().total_cmp(&other.to_f64())
                }
            }
        }
    }
}

/// Converts an IEEE 754 binary64 (`f64`) to exact IEEE 754-2008 binary16 (`u16`)
/// using single-rounding round-to-nearest-ties-to-even (no intermediate `f32` double-rounding).
///
/// Edge cases:
/// - `NaN` -> canonical quiet NaN (`0x7E00`)
/// - `±Infinity` -> `0x7C00` / `0xFC00`
/// - `±0.0` -> `0x0000` / `0x8000` (sign preserved)
/// - `|x| >= 65520.0` -> `±Infinity`
/// - `2^-25 < |x| < 2^-14` -> subnormal (rounds to `0x0400` on carry)
/// - `|x| <= 2^-25` -> `±0.0` (exact `2^-25` ties to even `0x0000`)
pub fn f64_to_f16_bits(x: f64) -> u16 {
    let bits = x.to_bits();
    let sign = ((bits >> 48) & 0x8000) as u16;
    let exp = ((bits >> 52) & 0x07FF) as i32;
    let frac = bits & 0x000F_FFFF_FFFF_FFFF;

    // NaN or Infinity
    if exp == 0x07FF {
        if frac != 0 {
            return Float16::CANONICAL_NAN.0;
        }
        return sign | 0x7C00;
    }

    // Zero or f64 subnormal (|x| < 2^-1022) -> signed zero
    if exp == 0 {
        return sign;
    }

    let unbiased = exp - 1023;

    // Guaranteed overflow to ±Infinity (|x| >= 2^16 = 65536)
    if unbiased > 15 {
        return sign | 0x7C00;
    }

    // Normal binary16 range: -14 <= unbiased <= 15
    if unbiased >= -14 {
        let mut f16_exp = (unbiased + 15) as u16;
        let mut f16_mant = (frac >> 42) as u16;
        let rem = frac & ((1u64 << 42) - 1);
        let half = 1u64 << 41;

        if rem > half || (rem == half && (f16_mant & 1) == 1) {
            f16_mant += 1;
            if f16_mant == 0x0400 {
                f16_mant = 0;
                f16_exp += 1;
                if f16_exp >= 31 {
                    return sign | 0x7C00;
                }
            }
        }
        return sign | (f16_exp << 10) | f16_mant;
    }

    // Subnormal binary16 range: -25 <= unbiased <= -15
    if unbiased >= -25 {
        let sig = (1u64 << 52) | frac;
        let shift = (28 - unbiased) as u32; // 43..=53
        let mut f16_mant = (sig >> shift) as u16;
        let mask = (1u64 << shift) - 1;
        let rem = sig & mask;
        let half = 1u64 << (shift - 1);

        if rem > half || (rem == half && (f16_mant & 1) == 1) {
            f16_mant += 1;
        }
        // Note: if f16_mant carries from 0x03FF to 0x0400, that bit pattern is
        // exp=1, mant=0 (2^-14), which is the exact smallest normal binary16!
        return sign | f16_mant;
    }

    // Underflow to signed zero (|x| < 2^-25)
    sign
}

/// Converts an IEEE 754-2008 binary16 bit pattern (`u16`) to an exact `f64`.
///
/// Preserves signed zeros, exact subnormal magnitudes, normal values, infinities,
/// and canonical quiet `f64::NAN`.
pub fn f16_bits_to_f64(bits: u16) -> f64 {
    let sign = ((bits & 0x8000) as u64) << 48;
    let exp = ((bits >> 10) & 0x001F) as i32;
    let mant = (bits & 0x03FF) as u64;

    if exp == 0 {
        if mant == 0 {
            return f64::from_bits(sign);
        }
        // Subnormal: normalize mantissa so bit 10 is set.
        // Leading zeros in a 16-bit value with mant in 1..=1023 is 6..=15.
        let lz = (mant as u16).leading_zeros() as i32; // 6..=15
        let shift = lz - 5; // 1..=10
        let norm_mant = (mant << shift) & 0x03FF;
        let f64_exp = ((1023 - 14 - shift) as u64) << 52;
        return f64::from_bits(sign | f64_exp | (norm_mant << 42));
    }

    if exp == 31 {
        if mant == 0 {
            return f64::from_bits(sign | 0x7FF0_0000_0000_0000);
        }
        return f64::NAN;
    }

    let f64_exp = ((exp - 15 + 1023) as u64) << 52;
    f64::from_bits(sign | f64_exp | (mant << 42))
}

/// Converts an `f32` to exact IEEE 754-2008 binary16 (`u16`) via lossless widening to `f64`.
pub fn f32_to_f16_bits(x: f32) -> u16 {
    f64_to_f16_bits(x as f64)
}

/// Converts an IEEE 754-2008 binary16 (`u16`) to an exact `f32`.
pub fn f16_bits_to_f32(bits: u16) -> f32 {
    f16_bits_to_f64(bits) as f32
}

/// ES2025 §21.3.2.17 `Math.f16round(x)`: returns the nearest IEEE 754 binary16
/// representation of `x` as an `f64`.
pub fn math_f16round(x: f64) -> f64 {
    f16_bits_to_f64(f64_to_f16_bits(x))
}

/// ES2025 `DataView.prototype.getFloat16` and `DataView.prototype.setFloat16` helpers.
pub struct DataViewFloat16;

impl DataViewFloat16 {
    /// Reads a binary16 value from `bytes` at `byte_offset` with the specified endianness.
    pub fn get_float16(bytes: &[u8], byte_offset: usize, little_endian: bool) -> Option<f64> {
        if byte_offset.checked_add(2)? > bytes.len() {
            return None;
        }
        let raw = if little_endian {
            u16::from_le_bytes([bytes[byte_offset], bytes[byte_offset + 1]])
        } else {
            u16::from_be_bytes([bytes[byte_offset], bytes[byte_offset + 1]])
        };
        Some(f16_bits_to_f64(raw))
    }

    /// Writes a binary16 value into `bytes` at `byte_offset` with the specified endianness.
    pub fn set_float16(
        bytes: &mut [u8],
        byte_offset: usize,
        value: f64,
        little_endian: bool,
    ) -> bool {
        let Some(end) = byte_offset.checked_add(2) else {
            return false;
        };
        if end > bytes.len() {
            return false;
        }
        let raw = f64_to_f16_bits(value);
        let encoded = if little_endian {
            raw.to_le_bytes()
        } else {
            raw.to_be_bytes()
        };
        bytes[byte_offset] = encoded[0];
        bytes[byte_offset + 1] = encoded[1];
        true
    }
}

/// ES2025 `Float16Array` backing store and TypedArray operations.
///
/// Stores 2 bytes per element in a raw byte buffer with configurable endianness
/// (defaulting to little-endian), supporting `get`, `set`, `fill`, `slice`, `subarray`,
/// `copy_within`, `reverse`, `includes`, `index_of`, `last_index_of`, `at`, `map`,
/// `filter`, `reduce`, and spec-compliant `sort` (`-0.0 < +0.0`, `NaN` at end).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Float16ArrayBuffer {
    bytes: Vec<u8>,
    byte_offset: usize,
    length: usize,
    endianness: Endianness,
}

/// Zero-copy borrowed view produced by `Float16ArrayBuffer::subarray`.
#[derive(Debug, Clone, Copy)]
pub struct Float16Subarray<'a> {
    bytes: &'a [u8],
    byte_offset: usize,
    length: usize,
    endianness: Endianness,
}

impl<'a> Float16Subarray<'a> {
    /// Number of binary16 elements in this subarray view.
    pub fn len(&self) -> usize {
        self.length
    }

    /// Returns `true` if this subarray has zero elements.
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// Byte offset into the underlying buffer.
    pub fn byte_offset(&self) -> usize {
        self.byte_offset
    }

    /// Byte length (`length * 2`).
    pub fn byte_length(&self) -> usize {
        self.length * 2
    }

    /// Reads the raw 16-bit IEEE 754 binary16 encoding at `index`.
    pub fn get_bits(&self, index: usize) -> Option<u16> {
        if index >= self.length {
            return None;
        }
        let off = self.byte_offset + index * 2;
        let b0 = self.bytes[off];
        let b1 = self.bytes[off + 1];
        Some(match self.endianness {
            Endianness::Little => u16::from_le_bytes([b0, b1]),
            Endianness::Big => u16::from_be_bytes([b0, b1]),
        })
    }

    /// Reads the `f64` value at `index`.
    pub fn get(&self, index: usize) -> Option<f64> {
        self.get_bits(index).map(f16_bits_to_f64)
    }

    /// Materializes all elements as a `Vec<f64>`.
    pub fn to_f64_vec(&self) -> Vec<f64> {
        (0..self.length)
            .map(|i| self.get(i).unwrap_or(f64::NAN))
            .collect()
    }

    /// Creates a nested subarray view with relative start/end clamping.
    pub fn subarray(&self, start: isize, end: Option<isize>) -> Float16Subarray<'a> {
        let (s, e) = clamp_relative_range(self.length, start, end);
        Float16Subarray {
            bytes: self.bytes,
            byte_offset: self.byte_offset + s * 2,
            length: e.saturating_sub(s),
            endianness: self.endianness,
        }
    }
}

impl Float16ArrayBuffer {
    /// Bytes per element (`Float16Array.BYTES_PER_ELEMENT === 2`).
    pub const BYTES_PER_ELEMENT: usize = 2;

    /// Allocates a zero-initialized `Float16ArrayBuffer` of `length` elements (little-endian).
    pub fn new(length: usize) -> Self {
        Self {
            bytes: vec![0u8; length * Self::BYTES_PER_ELEMENT],
            byte_offset: 0,
            length,
            endianness: Endianness::Little,
        }
    }

    /// Allocates a zero-initialized `Float16ArrayBuffer` with explicit endianness.
    pub fn with_endianness(length: usize, endianness: Endianness) -> Self {
        Self {
            bytes: vec![0u8; length * Self::BYTES_PER_ELEMENT],
            byte_offset: 0,
            length,
            endianness,
        }
    }

    /// Constructs a `Float16ArrayBuffer` from a slice of `f64` values.
    pub fn from_f64_slice(values: &[f64]) -> Self {
        let mut buf = Self::new(values.len());
        for (i, &v) in values.iter().enumerate() {
            buf.set(i, v);
        }
        buf
    }

    /// Wraps an existing byte buffer at `byte_offset` with `length` elements.
    /// Returns `None` if `byte_offset` is not 2-byte aligned or exceeds buffer bounds.
    pub fn from_raw_bytes(
        bytes: Vec<u8>,
        byte_offset: usize,
        length: usize,
        endianness: Endianness,
    ) -> Option<Self> {
        if byte_offset % Self::BYTES_PER_ELEMENT != 0 {
            return None;
        }
        let byte_len = length.checked_mul(Self::BYTES_PER_ELEMENT)?;
        if byte_offset.checked_add(byte_len)? > bytes.len() {
            return None;
        }
        Some(Self {
            bytes,
            byte_offset,
            length,
            endianness,
        })
    }

    /// Element count.
    pub fn len(&self) -> usize {
        self.length
    }

    /// Returns `true` if `len() == 0`.
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// Byte offset into underlying buffer.
    pub fn byte_offset(&self) -> usize {
        self.byte_offset
    }

    /// Byte length (`len() * 2`).
    pub fn byte_length(&self) -> usize {
        self.length * Self::BYTES_PER_ELEMENT
    }

    /// Borrows the raw backing bytes of this typed array view.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[self.byte_offset..self.byte_offset + self.byte_length()]
    }

    /// Reads the raw 16-bit binary16 encoding at `index`.
    pub fn get_bits(&self, index: usize) -> Option<u16> {
        if index >= self.length {
            return None;
        }
        let off = self.byte_offset + index * 2;
        let b0 = self.bytes[off];
        let b1 = self.bytes[off + 1];
        Some(match self.endianness {
            Endianness::Little => u16::from_le_bytes([b0, b1]),
            Endianness::Big => u16::from_be_bytes([b0, b1]),
        })
    }

    /// Reads the `f64` value at `index`.
    pub fn get(&self, index: usize) -> Option<f64> {
        self.get_bits(index).map(f16_bits_to_f64)
    }

    /// ES2022 `TypedArray.prototype.at(index)` supporting negative indices.
    pub fn at(&self, index: isize) -> Option<f64> {
        let len = self.length as isize;
        let k = if index < 0 { len + index } else { index };
        if k < 0 || k >= len {
            None
        } else {
            self.get(k as usize)
        }
    }

    /// Writes a raw 16-bit binary16 bit pattern at `index`.
    pub fn set_bits(&mut self, index: usize, bits: u16) -> bool {
        if index >= self.length {
            return false;
        }
        let off = self.byte_offset + index * 2;
        let enc = match self.endianness {
            Endianness::Little => bits.to_le_bytes(),
            Endianness::Big => bits.to_be_bytes(),
        };
        self.bytes[off] = enc[0];
        self.bytes[off + 1] = enc[1];
        true
    }

    /// Rounds `value` to binary16 and writes it at `index`.
    pub fn set(&mut self, index: usize, value: f64) -> bool {
        self.set_bits(index, f64_to_f16_bits(value))
    }

    /// ES2025 `TypedArray.prototype.fill(value, start, end)`.
    pub fn fill(&mut self, value: f64, start: isize, end: Option<isize>) {
        let (s, e) = clamp_relative_range(self.length, start, end);
        let bits = f64_to_f16_bits(value);
        for i in s..e {
            self.set_bits(i, bits);
        }
    }

    /// ES2025 `TypedArray.prototype.slice(start, end)` — allocates a new `Float16ArrayBuffer`.
    pub fn slice(&self, start: isize, end: Option<isize>) -> Self {
        let (s, e) = clamp_relative_range(self.length, start, end);
        let count = e.saturating_sub(s);
        let src_start = self.byte_offset + s * 2;
        let src_end = src_start + count * 2;
        Self {
            bytes: self.bytes[src_start..src_end].to_vec(),
            byte_offset: 0,
            length: count,
            endianness: self.endianness,
        }
    }

    /// ES2025 `TypedArray.prototype.subarray(start, end)` — zero-copy view.
    pub fn subarray(&self, start: isize, end: Option<isize>) -> Float16Subarray<'_> {
        let (s, e) = clamp_relative_range(self.length, start, end);
        Float16Subarray {
            bytes: &self.bytes,
            byte_offset: self.byte_offset + s * 2,
            length: e.saturating_sub(s),
            endianness: self.endianness,
        }
    }

    /// ES2025 `TypedArray.prototype.copyWithin(target, start, end)`.
    pub fn copy_within(&mut self, target: isize, start: isize, end: Option<isize>) {
        let (to, _) = clamp_relative_range(self.length, target, None);
        let (from, final_end) = clamp_relative_range(self.length, start, end);
        let count = final_end
            .saturating_sub(from)
            .min(self.length.saturating_sub(to));
        if count == 0 || from == to {
            return;
        }
        let src_byte_start = self.byte_offset + from * 2;
        let src_byte_end = src_byte_start + count * 2;
        let dst_byte_start = self.byte_offset + to * 2;
        self.bytes
            .copy_within(src_byte_start..src_byte_end, dst_byte_start);
    }

    /// ES2025 `TypedArray.prototype.reverse()`.
    pub fn reverse(&mut self) {
        let mut lo = 0;
        let mut hi = self.length;
        while lo + 1 < hi {
            hi -= 1;
            let a = self.get_bits(lo).unwrap_or(0);
            let b = self.get_bits(hi).unwrap_or(0);
            self.set_bits(lo, b);
            self.set_bits(hi, a);
            lo += 1;
        }
    }

    /// ES2025 `TypedArray.prototype.sort()` with exact numeric ordering:
    /// `-Infinity < ... < -0.0 < +0.0 < ... < +Infinity < NaN` (stable sort).
    pub fn sort(&mut self) {
        let mut elems: Vec<Float16> = (0..self.length)
            .map(|i| Float16(self.get_bits(i).unwrap_or(0)))
            .collect();
        elems.sort_by(|a, b| a.es_typed_array_cmp(*b));
        for (i, val) in elems.into_iter().enumerate() {
            self.set_bits(i, val.0);
        }
    }

    /// ES2025 `TypedArray.prototype.sort(comparefn)` with custom comparator.
    pub fn sort_by<F>(&mut self, mut compare: F)
    where
        F: FnMut(f64, f64) -> std::cmp::Ordering,
    {
        let mut elems: Vec<Float16> = (0..self.length)
            .map(|i| Float16(self.get_bits(i).unwrap_or(0)))
            .collect();
        elems.sort_by(|a, b| compare(a.to_f64(), b.to_f64()));
        for (i, val) in elems.into_iter().enumerate() {
            self.set_bits(i, val.0);
        }
    }

    /// ES2025 `TypedArray.prototype.includes(searchElement, fromIndex)` using `SameValueZero`.
    pub fn includes(&self, search: f64, from_index: isize) -> bool {
        let (start, _) = clamp_relative_range(self.length, from_index, None);
        for i in start..self.length {
            if let Some(v) = self.get(i) {
                if (search.is_nan() && v.is_nan()) || v == search {
                    return true;
                }
            }
        }
        false
    }

    /// ES2025 `TypedArray.prototype.indexOf(searchElement, fromIndex)` using strict equality (`NaN != NaN`).
    pub fn index_of(&self, search: f64, from_index: isize) -> Option<usize> {
        if search.is_nan() {
            return None;
        }
        let (start, _) = clamp_relative_range(self.length, from_index, None);
        for i in start..self.length {
            if let Some(v) = self.get(i) {
                if v == search {
                    return Some(i);
                }
            }
        }
        None
    }

    /// ES2025 `TypedArray.prototype.lastIndexOf(searchElement, fromIndex)`.
    pub fn last_index_of(&self, search: f64, from_index: Option<isize>) -> Option<usize> {
        if search.is_nan() || self.length == 0 {
            return None;
        }
        let len = self.length as isize;
        let from = match from_index {
            None => len - 1,
            Some(idx) if idx < 0 => len + idx,
            Some(idx) => idx.min(len - 1),
        };
        if from < 0 {
            return None;
        }
        for i in (0..=from as usize).rev() {
            if let Some(v) = self.get(i) {
                if v == search {
                    return Some(i);
                }
            }
        }
        None
    }

    /// Maps each element through `f` and returns a new `Float16ArrayBuffer`.
    pub fn map<F>(&self, mut f: F) -> Self
    where
        F: FnMut(f64, usize) -> f64,
    {
        let mut out = Self::with_endianness(self.length, self.endianness);
        for i in 0..self.length {
            if let Some(v) = self.get(i) {
                out.set(i, f(v, i));
            }
        }
        out
    }

    /// Filters elements matching `predicate` into a new `Float16ArrayBuffer`.
    pub fn filter<F>(&self, mut predicate: F) -> Self
    where
        F: FnMut(f64, usize) -> bool,
    {
        let mut kept = Vec::new();
        for i in 0..self.length {
            if let Some(v) = self.get(i) {
                if predicate(v, i) {
                    kept.push(v);
                }
            }
        }
        let mut out = Self::with_endianness(kept.len(), self.endianness);
        for (i, v) in kept.into_iter().enumerate() {
            out.set(i, v);
        }
        out
    }

    /// Materializes all elements as a `Vec<f64>`.
    pub fn to_f64_vec(&self) -> Vec<f64> {
        (0..self.length)
            .map(|i| self.get(i).unwrap_or(f64::NAN))
            .collect()
    }
}

fn clamp_relative_range(len: usize, start: isize, end: Option<isize>) -> (usize, usize) {
    let len_i = len as isize;
    let s = if start < 0 {
        (len_i + start).max(0) as usize
    } else {
        (start as usize).min(len)
    };
    let e = match end {
        None => len,
        Some(ev) if ev < 0 => (len_i + ev).max(0) as usize,
        Some(ev) => (ev as usize).min(len),
    };
    (s, e)
}

// ============================================================================
// E-15: RegExp `/v` Unicode Sets, Duplicate Named Groups & `RegExp.escape`
// ============================================================================

/// Shorthand character class inside a RegExp `/v` character class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShorthandClass {
    /// `\d` (`[0-9]`)
    Digit,
    /// `\D` (`[^0-9]`)
    NonDigit,
    /// `\w` (`[0-9A-Za-z_]`)
    Word,
    /// `\W` (`[^0-9A-Za-z_]`)
    NonWord,
    /// `\s` (ES WhiteSpace + LineTerminator)
    Space,
    /// `\S` (`[^\s]`)
    NonSpace,
}

/// AST for ES2024 RegExp `/v` Unicode Set character classes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnicodeSetExpr {
    /// A single Unicode scalar value.
    Char(char),
    /// An inclusive code-point range `start..=end`.
    Range(char, char),
    /// A `\q{...}` string disjunction (each alternative may be 0, 1, or more code points).
    StringDisjunction(Vec<String>),
    /// A Unicode property escape `\p{...}` or `\P{...}`.
    UnicodeProperty {
        name: String,
        value: Option<String>,
        negated: bool,
    },
    /// A shorthand character class (`\d`, `\w`, `\s`, etc.).
    Shorthand(ShorthandClass),
    /// Union of operand expressions (`[A B C]`).
    Union(Vec<UnicodeSetExpr>),
    /// Intersection of operand expressions (`[A && B && C]`).
    Intersection(Vec<UnicodeSetExpr>),
    /// Left-associative subtraction of operand expressions (`[A -- B -- C]`).
    Subtraction(Vec<UnicodeSetExpr>),
    /// Complement (`[^...]`).
    Complement(Box<UnicodeSetExpr>),
}

/// Errors produced when parsing or evaluating a RegExp `/v` Unicode Set expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnicodeSetError {
    UnexpectedEof,
    ExpectedChar { expected: char, offset: usize },
    InvalidRange { start: char, end: char },
    ReservedPunctuator { token: String, offset: usize },
    MixedSetOperators { offset: usize },
    ComplementOfStringsNotAllowed,
    NegatedPropertyOfStrings { property: String },
    UnknownUnicodeProperty { property: String },
    InvalidEscape { offset: usize },
}

impl fmt::Display for UnicodeSetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => write!(f, "Unexpected end of /v character class"),
            Self::ExpectedChar { expected, offset } => {
                write!(f, "Expected `{expected}` at offset {offset}")
            }
            Self::InvalidRange { start, end } => {
                write!(f, "Invalid character range `{start}`-`{end}` (out of order)")
            }
            Self::ReservedPunctuator { token, offset } => {
                write!(
                    f,
                    "Unescaped reserved /v punctuator `{token}` at offset {offset}"
                )
            }
            Self::MixedSetOperators { offset } => {
                write!(
                    f,
                    "Cannot mix `&&` and `--` at the same level without nested `[...]` at offset {offset}"
                )
            }
            Self::ComplementOfStringsNotAllowed => {
                write!(
                    f,
                    "Negated /v character class `[^...]` cannot contain multi-code-point strings"
                )
            }
            Self::NegatedPropertyOfStrings { property } => {
                write!(
                    f,
                    "Negated property `\\P{{{property}}}` is invalid for a property of strings"
                )
            }
            Self::UnknownUnicodeProperty { property } => {
                write!(f, "Unknown Unicode property `{property}`")
            }
            Self::InvalidEscape { offset } => {
                write!(f, "Invalid escape sequence in /v class at offset {offset}")
            }
        }
    }
}

/// Evaluated Unicode Set value: disjoint sorted code-point intervals plus
/// multi-code-point (or empty) strings from `\q{...}` or properties of strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnicodeSetValue {
    /// Sorted, disjoint, merged inclusive Unicode scalar ranges `(lo, hi)`.
    pub ranges: Vec<(u32, u32)>,
    /// Multi-code-point or empty strings (`len != 1` in chars). Single-char strings
    /// are normalized into `ranges` so set algebra is canonical!
    pub strings: BTreeSet<String>,
}

impl UnicodeSetValue {
    /// Empty Unicode set.
    pub fn empty() -> Self {
        Self {
            ranges: Vec::new(),
            strings: BTreeSet::new(),
        }
    }

    /// Creates a set containing a single code point.
    pub fn from_char(c: char) -> Self {
        let cp = c as u32;
        Self {
            ranges: vec![(cp, cp)],
            strings: BTreeSet::new(),
        }
    }

    /// Creates a set from an inclusive range `lo..=hi`.
    pub fn from_range(lo: u32, hi: u32) -> Self {
        if lo > hi {
            return Self::empty();
        }
        Self {
            ranges: vec![(lo, hi)],
            strings: BTreeSet::new(),
        }
    }

    /// Creates a set from a slice of unsorted/overlapping `(lo, hi)` ranges.
    pub fn from_ranges(mut ranges: Vec<(u32, u32)>) -> Self {
        ranges.retain(|&(lo, hi)| lo <= hi);
        ranges.sort_unstable();
        let merged = merge_intervals(ranges);
        Self {
            ranges: merged,
            strings: BTreeSet::new(),
        }
    }

    /// Inserts a string into this set, normalizing 1-char strings into `ranges`.
    pub fn insert_string(&mut self, s: String) {
        let mut chars = s.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            let cp = c as u32;
            self.ranges.push((cp, cp));
            self.ranges.sort_unstable();
            self.ranges = merge_intervals(std::mem::take(&mut self.ranges));
        } else {
            self.strings.insert(s);
        }
    }

    /// Returns `true` if this set contains any string of length != 1 code point.
    pub fn may_contain_strings(&self) -> bool {
        !self.strings.is_empty()
    }

    /// Set union (`A ∪ B`).
    pub fn union(&self, other: &Self) -> Self {
        let mut combined = Vec::with_capacity(self.ranges.len() + other.ranges.len());
        combined.extend_from_slice(&self.ranges);
        combined.extend_from_slice(&other.ranges);
        combined.sort_unstable();
        let ranges = merge_intervals(combined);
        let mut strings = self.strings.clone();
        strings.extend(other.strings.iter().cloned());
        Self { ranges, strings }
    }

    /// Set intersection (`A ∩ B`).
    pub fn intersection(&self, other: &Self) -> Self {
        let mut out = Vec::new();
        let mut i = 0;
        let mut j = 0;
        while i < self.ranges.len() && j < other.ranges.len() {
            let (a0, a1) = self.ranges[i];
            let (b0, b1) = other.ranges[j];
            let lo = a0.max(b0);
            let hi = a1.min(b1);
            if lo <= hi {
                out.push((lo, hi));
            }
            if a1 < b1 {
                i += 1;
            } else {
                j += 1;
            }
        }
        let strings: BTreeSet<String> = self
            .strings
            .intersection(&other.strings)
            .cloned()
            .collect();
        Self {
            ranges: out,
            strings,
        }
    }

    /// Set subtraction (`A \ B`).
    pub fn subtraction(&self, other: &Self) -> Self {
        let mut out = Vec::new();
        let mut j = 0;
        for &(mut lo, hi) in &self.ranges {
            while j < other.ranges.len() && other.ranges[j].1 < lo {
                j += 1;
            }
            let mut k = j;
            while k < other.ranges.len() && other.ranges[k].0 <= hi {
                let (b0, b1) = other.ranges[k];
                if b0 > lo {
                    out.push((lo, b0 - 1));
                }
                if b1 >= hi {
                    lo = hi.saturating_add(1);
                    break;
                }
                lo = b1 + 1;
                k += 1;
            }
            if lo <= hi {
                out.push((lo, hi));
            }
        }
        let strings: BTreeSet<String> = self
            .strings
            .difference(&other.strings)
            .cloned()
            .collect();
        Self {
            ranges: out,
            strings,
        }
    }

    /// Complement across all Unicode code points `0x0000..=0x10FFFF` (excluding surrogates
    /// if desired, or full Unicode scalar range). Returns `Err` if `self` contains strings.
    pub fn complement(&self) -> Result<Self, UnicodeSetError> {
        if self.may_contain_strings() {
            return Err(UnicodeSetError::ComplementOfStringsNotAllowed);
        }
        let universe = Self {
            ranges: vec![(0x0000, 0xD7FF), (0xE000, 0x10_FFFF)],
            strings: BTreeSet::new(),
        };
        Ok(universe.subtraction(self))
    }

    /// Applies Unicode Simple Case Folding (for `/iv` RegExp mode) to this set.
    pub fn apply_case_fold(&self) -> Self {
        let mut new_ranges = self.ranges.clone();
        for &(lo, hi) in &self.ranges {
            // Fast path for ASCII letters
            let ascii_lo = lo.max(b'A' as u32);
            let ascii_hi = hi.min(b'Z' as u32);
            if ascii_lo <= ascii_hi {
                new_ranges.push((ascii_lo + 32, ascii_hi + 32));
            }
            let lower_lo = lo.max(b'a' as u32);
            let lower_hi = hi.min(b'z' as u32);
            if lower_lo <= lower_hi {
                new_ranges.push((lower_lo - 32, lower_hi - 32));
            }
            // Key Unicode simple case folding pairs (Latin-1, Greek, Kelvin/Long S)
            if lo <= 0x00DF && hi >= 0x00DF {
                // 'ß' does not simple-fold to ASCII, but 'ſ' (0x017F) folds to 's'/'S'
            }
            if lo <= 0x017F && hi >= 0x017F {
                new_ranges.push((b's' as u32, b's' as u32));
                new_ranges.push((b'S' as u32, b'S' as u32));
            }
            if (lo <= b's' as u32 && hi >= b's' as u32)
                || (lo <= b'S' as u32 && hi >= b'S' as u32)
            {
                new_ranges.push((0x017F, 0x017F));
            }
            if lo <= 0x212A && hi >= 0x212A {
                // Kelvin sign K -> 'k'/'K'
                new_ranges.push((b'k' as u32, b'k' as u32));
                new_ranges.push((b'K' as u32, b'K' as u32));
            }
            if (lo <= b'k' as u32 && hi >= b'k' as u32)
                || (lo <= b'K' as u32 && hi >= b'K' as u32)
            {
                new_ranges.push((0x212A, 0x212A));
            }
            // Greek uppercase 0x0391..=0x03A9 <-> lowercase 0x03B1..=0x03C9
            let g_up_lo = lo.max(0x0391);
            let g_up_hi = hi.min(0x03A9);
            if g_up_lo <= g_up_hi {
                new_ranges.push((g_up_lo + 32, g_up_hi + 32));
            }
            let g_lo_lo = lo.max(0x03B1);
            let g_lo_hi = hi.min(0x03C9);
            if g_lo_lo <= g_lo_hi {
                new_ranges.push((g_lo_lo - 32, g_lo_hi - 32));
            }
        }
        new_ranges.sort_unstable();
        let merged = merge_intervals(new_ranges);

        let mut new_strings = BTreeSet::new();
        for s in &self.strings {
            new_strings.insert(s.clone());
            new_strings.insert(s.to_lowercase());
            new_strings.insert(s.to_uppercase());
        }
        Self {
            ranges: merged,
            strings: new_strings,
        }
    }

    /// Returns `true` if single code point `c` is in this set.
    pub fn contains_char(&self, c: char) -> bool {
        let cp = c as u32;
        self.ranges
            .binary_search_by(|&(lo, hi)| {
                if cp < lo {
                    std::cmp::Ordering::Greater
                } else if cp > hi {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_ok()
    }

    /// Matches the longest prefix of `input` belonging to this Unicode Set
    /// (per ES2024 `/v` semantics: longest strings first, then single code point,
    /// then empty string if present). Returns matched byte length.
    pub fn matches_prefix(&self, input: &str) -> Option<usize> {
        // Check multi-code-point strings longest-first
        let mut best_str_len: Option<usize> = None;
        for s in &self.strings {
            if !s.is_empty() && input.starts_with(s.as_str()) {
                best_str_len = Some(best_str_len.map_or(s.len(), |b| b.max(s.len())));
            }
        }
        if best_str_len.is_some() {
            return best_str_len;
        }
        if let Some(ch) = input.chars().next() {
            if self.contains_char(ch) {
                return Some(ch.len_utf8());
            }
        }
        if self.strings.contains("") {
            return Some(0);
        }
        None
    }

    /// Total number of individual code points represented by `ranges`.
    pub fn code_point_count(&self) -> u64 {
        self.ranges
            .iter()
            .map(|&(lo, hi)| (hi - lo) as u64 + 1)
            .sum()
    }
}

fn merge_intervals(sorted: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(sorted.len());
    for (lo, hi) in sorted {
        if let Some(last) = merged.last_mut() {
            if lo <= last.1.saturating_add(1) {
                last.1 = last.1.max(hi);
                continue;
            }
        }
        merged.push((lo, hi));
    }
    merged
}

/// Recursive-descent parser for ES2024 RegExp `/v` Unicode Set character classes `[...]`.
pub struct UnicodeSetParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> UnicodeSetParser<'a> {
    /// Parses a complete `/v` character class expression starting with `[` and ending with `]`.
    pub fn parse(src: &'a str) -> Result<UnicodeSetExpr, UnicodeSetError> {
        let mut parser = Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        };
        let expr = parser.parse_class()?;
        if parser.pos != parser.bytes.len() {
            return Err(UnicodeSetError::ExpectedChar {
                expected: ']',
                offset: parser.pos,
            });
        }
        Ok(expr)
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_two_ascii(&self) -> Option<(u8, u8)> {
        if self.pos + 2 <= self.bytes.len() {
            Some((self.bytes[self.pos], self.bytes[self.pos + 1]))
        } else {
            None
        }
    }

    fn next_char(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn parse_class(&mut self) -> Result<UnicodeSetExpr, UnicodeSetError> {
        let start = self.pos;
        match self.next_char() {
            Some('[') => {}
            _ => {
                return Err(UnicodeSetError::ExpectedChar {
                    expected: '[',
                    offset: start,
                })
            }
        }

        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };

        // Empty class `[]` or `[^]`
        if self.peek() == Some(']') {
            self.pos += 1;
            let empty = UnicodeSetExpr::Union(Vec::new());
            return Ok(if negated {
                UnicodeSetExpr::Complement(Box::new(empty))
            } else {
                empty
            });
        }

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum SetOpMode {
            Undetermined,
            Union,
            Intersection,
            Subtraction,
        }

        let mut mode = SetOpMode::Undetermined;
        let mut items: Vec<UnicodeSetExpr> = Vec::new();

        while let Some(c) = self.peek() {
            if c == ']' {
                self.pos += 1;
                let inner = match mode {
                    SetOpMode::Undetermined | SetOpMode::Union => {
                        if items.len() == 1 {
                            items.remove(0)
                        } else {
                            UnicodeSetExpr::Union(items)
                        }
                    }
                    SetOpMode::Intersection => UnicodeSetExpr::Intersection(items),
                    SetOpMode::Subtraction => UnicodeSetExpr::Subtraction(items),
                };
                return Ok(if negated {
                    UnicodeSetExpr::Complement(Box::new(inner))
                } else {
                    inner
                });
            }

            // Check set operators `&&` and `--` after at least one operand
            if !items.is_empty() {
                if let Some((b'&', b'&')) = self.peek_two_ascii() {
                    if mode == SetOpMode::Subtraction || mode == SetOpMode::Union {
                        return Err(UnicodeSetError::MixedSetOperators { offset: self.pos });
                    }
                    mode = SetOpMode::Intersection;
                    self.pos += 2;
                    let rhs = self.parse_operand()?;
                    items.push(rhs);
                    continue;
                }
                if let Some((b'-', b'-')) = self.peek_two_ascii() {
                    if mode == SetOpMode::Intersection || mode == SetOpMode::Union {
                        return Err(UnicodeSetError::MixedSetOperators { offset: self.pos });
                    }
                    mode = SetOpMode::Subtraction;
                    self.pos += 2;
                    let rhs = self.parse_operand()?;
                    items.push(rhs);
                    continue;
                }
                // Implicit union operand
                if mode == SetOpMode::Intersection || mode == SetOpMode::Subtraction {
                    return Err(UnicodeSetError::MixedSetOperators { offset: self.pos });
                }
                mode = SetOpMode::Union;
            }

            let operand = self.parse_operand()?;
            items.push(operand);
        }

        Err(UnicodeSetError::UnexpectedEof)
    }

    fn parse_operand(&mut self) -> Result<UnicodeSetExpr, UnicodeSetError> {
        let Some(c) = self.peek() else {
            return Err(UnicodeSetError::UnexpectedEof);
        };

        // Nested class `[...]`
        if c == '[' {
            return self.parse_class();
        }

        // Check reserved double punctuators (ES2024 §22.2.1 ClassSetReservedDoublePunctuator)
        if let Some((a, b)) = self.peek_two_ascii() {
            if a == b
                && matches!(
                    a,
                    b'&' | b'!'
                        | b'#'
                        | b'$'
                        | b'%'
                        | b'*'
                        | b'+'
                        | b','
                        | b'.'
                        | b':'
                        | b';'
                        | b'<'
                        | b'='
                        | b'>'
                        | b'?'
                        | b'@'
                        | b'^'
                        | b'`'
                        | b'~'
                )
            {
                return Err(UnicodeSetError::ReservedPunctuator {
                    token: format!("{}{}", a as char, b as char),
                    offset: self.pos,
                });
            }
        }

        // Single reserved punctuators in /v mode: `( ) [ ] { } / - |`
        if matches!(c, '(' | ')' | '{' | '}' | '/' | '-' | '|') {
            return Err(UnicodeSetError::ReservedPunctuator {
                token: c.to_string(),
                offset: self.pos,
            });
        }

        // Escape sequence or single character (possibly start of range `a-z`)
        if c == '\\' {
            let expr = self.parse_escape()?;
            if let UnicodeSetExpr::Char(start_ch) = expr {
                return self.maybe_parse_range(start_ch);
            }
            return Ok(expr);
        }

        self.pos += c.len_utf8();
        self.maybe_parse_range(c)
    }

    fn maybe_parse_range(&mut self, start_ch: char) -> Result<UnicodeSetExpr, UnicodeSetError> {
        // Only treat `-` as range separator if NOT followed by `-` (which is `--` subtraction)
        // and NOT followed by `]` (in /v mode trailing `-` is a syntax error anyway).
        if self.peek() == Some('-') && self.peek_two_ascii() != Some((b'-', b'-')) {
            self.pos += 1; // consume '-'
            let end_ch = self.parse_range_endpoint()?;
            if start_ch > end_ch {
                return Err(UnicodeSetError::InvalidRange {
                    start: start_ch,
                    end: end_ch,
                });
            }
            return Ok(UnicodeSetExpr::Range(start_ch, end_ch));
        }
        Ok(UnicodeSetExpr::Char(start_ch))
    }

    fn parse_range_endpoint(&mut self) -> Result<char, UnicodeSetError> {
        let Some(c) = self.peek() else {
            return Err(UnicodeSetError::UnexpectedEof);
        };
        if c == '\\' {
            match self.parse_escape()? {
                UnicodeSetExpr::Char(ch) => Ok(ch),
                _ => Err(UnicodeSetError::InvalidEscape { offset: self.pos }),
            }
        } else if matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | '/' | '-' | '|') {
            Err(UnicodeSetError::ReservedPunctuator {
                token: c.to_string(),
                offset: self.pos,
            })
        } else {
            self.pos += c.len_utf8();
            Ok(c)
        }
    }

    fn parse_escape(&mut self) -> Result<UnicodeSetExpr, UnicodeSetError> {
        let esc_start = self.pos;
        self.pos += 1; // skip '\'
        let Some(c) = self.next_char() else {
            return Err(UnicodeSetError::InvalidEscape { offset: esc_start });
        };

        match c {
            'd' => Ok(UnicodeSetExpr::Shorthand(ShorthandClass::Digit)),
            'D' => Ok(UnicodeSetExpr::Shorthand(ShorthandClass::NonDigit)),
            'w' => Ok(UnicodeSetExpr::Shorthand(ShorthandClass::Word)),
            'W' => Ok(UnicodeSetExpr::Shorthand(ShorthandClass::NonWord)),
            's' => Ok(UnicodeSetExpr::Shorthand(ShorthandClass::Space)),
            'S' => Ok(UnicodeSetExpr::Shorthand(ShorthandClass::NonSpace)),
            'n' => Ok(UnicodeSetExpr::Char('\n')),
            'r' => Ok(UnicodeSetExpr::Char('\r')),
            't' => Ok(UnicodeSetExpr::Char('\t')),
            'f' => Ok(UnicodeSetExpr::Char('\u{000C}')),
            'v' => Ok(UnicodeSetExpr::Char('\u{000B}')),
            'b' => Ok(UnicodeSetExpr::Char('\u{0008}')),
            '0' => Ok(UnicodeSetExpr::Char('\0')),
            'x' => {
                let cp = self.parse_hex_fixed(2, esc_start)?;
                let ch = char::from_u32(cp)
                    .ok_or(UnicodeSetError::InvalidEscape { offset: esc_start })?;
                Ok(UnicodeSetExpr::Char(ch))
            }
            'u' => {
                if self.peek() == Some('{') {
                    self.pos += 1;
                    let mut cp = 0u32;
                    let mut digits = 0usize;
                    while let Some(ch) = self.peek() {
                        if ch == '}' {
                            self.pos += 1;
                            break;
                        }
                        let d = hex_val_u16(ch as u16)
                            .ok_or(UnicodeSetError::InvalidEscape { offset: esc_start })?;
                        cp = cp.saturating_mul(16).saturating_add(d as u32);
                        if cp > 0x10_FFFF {
                            return Err(UnicodeSetError::InvalidEscape { offset: esc_start });
                        }
                        digits += 1;
                        self.pos += ch.len_utf8();
                    }
                    if digits == 0 {
                        return Err(UnicodeSetError::InvalidEscape { offset: esc_start });
                    }
                    let ch = char::from_u32(cp)
                        .ok_or(UnicodeSetError::InvalidEscape { offset: esc_start })?;
                    Ok(UnicodeSetExpr::Char(ch))
                } else {
                    let cp = self.parse_hex_fixed(4, esc_start)?;
                    let ch = char::from_u32(cp)
                        .ok_or(UnicodeSetError::InvalidEscape { offset: esc_start })?;
                    Ok(UnicodeSetExpr::Char(ch))
                }
            }
            'p' | 'P' => {
                let negated = c == 'P';
                if self.next_char() != Some('{') {
                    return Err(UnicodeSetError::InvalidEscape { offset: esc_start });
                }
                let prop_start = self.pos;
                while let Some(ch) = self.peek() {
                    if ch == '}' {
                        break;
                    }
                    self.pos += ch.len_utf8();
                }
                let body = &self.src[prop_start..self.pos];
                if self.next_char() != Some('}') || body.is_empty() {
                    return Err(UnicodeSetError::InvalidEscape { offset: esc_start });
                }
                if let Some((name, val)) = body.split_once('=') {
                    Ok(UnicodeSetExpr::UnicodeProperty {
                        name: name.to_string(),
                        value: Some(val.to_string()),
                        negated,
                    })
                } else {
                    Ok(UnicodeSetExpr::UnicodeProperty {
                        name: body.to_string(),
                        value: None,
                        negated,
                    })
                }
            }
            'q' => {
                if self.next_char() != Some('{') {
                    return Err(UnicodeSetError::InvalidEscape { offset: esc_start });
                }
                let mut alts = Vec::new();
                let mut cur = String::new();
                loop {
                    let Some(ch) = self.peek() else {
                        return Err(UnicodeSetError::UnexpectedEof);
                    };
                    if ch == '}' {
                        self.pos += 1;
                        alts.push(cur);
                        break;
                    }
                    if ch == '|' {
                        self.pos += 1;
                        alts.push(std::mem::take(&mut cur));
                        continue;
                    }
                    if ch == '\\' {
                        match self.parse_escape()? {
                            UnicodeSetExpr::Char(decoded) => cur.push(decoded),
                            _ => {
                                return Err(UnicodeSetError::InvalidEscape { offset: self.pos });
                            }
                        }
                    } else {
                        self.pos += ch.len_utf8();
                        cur.push(ch);
                    }
                }
                Ok(UnicodeSetExpr::StringDisjunction(alts))
            }
            // Escaped punctuators and identity escapes permitted in /v mode
            '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
            | '/' | '-' | '&' | '!' | '#' | '%' | ',' | ':' | ';' | '<' | '=' | '>' | '@' | '`'
            | '~' => Ok(UnicodeSetExpr::Char(c)),
            _ => Err(UnicodeSetError::InvalidEscape { offset: esc_start }),
        }
    }

    fn parse_hex_fixed(&mut self, count: usize, err_offset: usize) -> Result<u32, UnicodeSetError> {
        if self.pos + count > self.bytes.len() {
            return Err(UnicodeSetError::InvalidEscape { offset: err_offset });
        }
        let mut val = 0u32;
        for _ in 0..count {
            let d = hex_val_u16(self.bytes[self.pos] as u16)
                .ok_or(UnicodeSetError::InvalidEscape { offset: err_offset })?;
            val = (val << 4) | (d as u32);
            self.pos += 1;
        }
        Ok(val)
    }
}

/// Evaluates `UnicodeSetExpr` ASTs into canonical `UnicodeSetValue`s.
pub struct UnicodeSetEvaluator {
    ignore_case: bool,
}

impl UnicodeSetEvaluator {
    /// Creates a case-sensitive `/v` evaluator.
    pub fn new() -> Self {
        Self { ignore_case: false }
    }

    /// Creates a case-insensitive `/iv` evaluator.
    pub fn ignore_case() -> Self {
        Self { ignore_case: true }
    }

    /// Parses and evaluates a `/v` character class literal string (e.g. `"[[a-z]--[aeiou]]"`).
    pub fn eval_pattern(&self, pattern: &str) -> Result<UnicodeSetValue, UnicodeSetError> {
        let ast = UnicodeSetParser::parse(pattern)?;
        self.eval(&ast)
    }

    /// Evaluates a `UnicodeSetExpr` AST.
    pub fn eval(&self, expr: &UnicodeSetExpr) -> Result<UnicodeSetValue, UnicodeSetError> {
        let val = self.eval_raw(expr)?;
        if self.ignore_case {
            Ok(val.apply_case_fold())
        } else {
            Ok(val)
        }
    }

    fn eval_raw(&self, expr: &UnicodeSetExpr) -> Result<UnicodeSetValue, UnicodeSetError> {
        match expr {
            UnicodeSetExpr::Char(c) => Ok(UnicodeSetValue::from_char(*c)),
            UnicodeSetExpr::Range(a, b) => {
                if a > b {
                    return Err(UnicodeSetError::InvalidRange { start: *a, end: *b });
                }
                Ok(UnicodeSetValue::from_range(*a as u32, *b as u32))
            }
            UnicodeSetExpr::StringDisjunction(alts) => {
                let mut set = UnicodeSetValue::empty();
                for s in alts {
                    set.insert_string(s.clone());
                }
                Ok(set)
            }
            UnicodeSetExpr::Shorthand(sh) => Ok(Self::eval_shorthand(*sh)),
            UnicodeSetExpr::UnicodeProperty {
                name,
                value,
                negated,
            } => Self::eval_unicode_property(name, value.as_deref(), *negated),
            UnicodeSetExpr::Union(items) => {
                let mut acc = UnicodeSetValue::empty();
                for item in items {
                    let v = self.eval_raw(item)?;
                    acc = acc.union(&v);
                }
                Ok(acc)
            }
            UnicodeSetExpr::Intersection(items) => {
                let mut iter = items.iter();
                let Some(first) = iter.next() else {
                    return Ok(UnicodeSetValue::empty());
                };
                let mut acc = self.eval_raw(first)?;
                for item in iter {
                    let v = self.eval_raw(item)?;
                    acc = acc.intersection(&v);
                }
                Ok(acc)
            }
            UnicodeSetExpr::Subtraction(items) => {
                let mut iter = items.iter();
                let Some(first) = iter.next() else {
                    return Ok(UnicodeSetValue::empty());
                };
                let mut acc = self.eval_raw(first)?;
                for item in iter {
                    let v = self.eval_raw(item)?;
                    acc = acc.subtraction(&v);
                }
                Ok(acc)
            }
            UnicodeSetExpr::Complement(inner) => {
                let v = self.eval_raw(inner)?;
                let v = if self.ignore_case {
                    v.apply_case_fold()
                } else {
                    v
                };
                v.complement()
            }
        }
    }

    fn eval_shorthand(sh: ShorthandClass) -> UnicodeSetValue {
        match sh {
            ShorthandClass::Digit => UnicodeSetValue::from_range(b'0' as u32, b'9' as u32),
            ShorthandClass::NonDigit => UnicodeSetValue::from_range(b'0' as u32, b'9' as u32)
                .complement()
                .unwrap_or_else(|_| UnicodeSetValue::empty()),
            ShorthandClass::Word => UnicodeSetValue::from_ranges(vec![
                (b'0' as u32, b'9' as u32),
                (b'A' as u32, b'Z' as u32),
                (b'_' as u32, b'_' as u32),
                (b'a' as u32, b'z' as u32),
            ]),
            ShorthandClass::NonWord => Self::eval_shorthand(ShorthandClass::Word)
                .complement()
                .unwrap_or_else(|_| UnicodeSetValue::empty()),
            ShorthandClass::Space => UnicodeSetValue::from_ranges(vec![
                (0x0009, 0x000D),
                (0x0020, 0x0020),
                (0x00A0, 0x00A0),
                (0x1680, 0x1680),
                (0x2000, 0x200A),
                (0x2028, 0x2029),
                (0x202F, 0x202F),
                (0x205F, 0x205F),
                (0x3000, 0x3000),
                (0xFEFF, 0xFEFF),
            ]),
            ShorthandClass::NonSpace => Self::eval_shorthand(ShorthandClass::Space)
                .complement()
                .unwrap_or_else(|_| UnicodeSetValue::empty()),
        }
    }

    fn eval_unicode_property(
        name: &str,
        value: Option<&str>,
        negated: bool,
    ) -> Result<UnicodeSetValue, UnicodeSetError> {
        // Properties of strings (ES2024 Table 66) cannot be negated with \P{...}.
        let is_prop_of_strings = matches!(
            name,
            "Basic_Emoji"
                | "Emoji_Keycap_Sequence"
                | "RGI_Emoji_Modifier_Sequence"
                | "RGI_Emoji_Flag_Sequence"
                | "RGI_Emoji_Tag_Sequence"
                | "RGI_Emoji_ZWJ_Sequence"
                | "RGI_Emoji"
        );
        if is_prop_of_strings {
            if negated {
                return Err(UnicodeSetError::NegatedPropertyOfStrings {
                    property: name.to_string(),
                });
            }
            let mut set = UnicodeSetValue::empty();
            match name {
                "Basic_Emoji" | "RGI_Emoji" => {
                    // Representative single code-point emojis + multi-code-point emoji sequences
                    set.ranges = merge_intervals(vec![
                        (0x231A, 0x231B),
                        (0x2600, 0x26FF),
                        (0x2700, 0x27BF),
                        (0x1F300, 0x1F5FF),
                        (0x1F600, 0x1F64F),
                        (0x1F680, 0x1F6FF),
                        (0x1F900, 0x1F9FF),
                    ]);
                    set.strings.insert("\u{2764}\u{FE0F}".to_string()); // ❤️
                    set.strings.insert("\u{1F468}\u{200D}\u{1F4BB}".to_string()); // 👨‍💻
                    if name == "RGI_Emoji" {
                        set.strings.insert("\u{1F1FA}\u{1F1F8}".to_string()); // 🇺🇸
                        set.strings.insert("#\u{FE0F}\u{20E3}".to_string()); // #️⃣
                    }
                }
                "Emoji_Keycap_Sequence" => {
                    for base in ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '#', '*'] {
                        set.strings.insert(format!("{base}\u{FE0F}\u{20E3}"));
                    }
                }
                "RGI_Emoji_Flag_Sequence" => {
                    set.strings.insert("\u{1F1FA}\u{1F1F8}".to_string());
                    set.strings.insert("\u{1F1EE}\u{1F1F3}".to_string());
                    set.strings.insert("\u{1F1EC}\u{1F1E7}".to_string());
                    set.strings.insert("\u{1F1EF}\u{1F1F5}".to_string());
                }
                "RGI_Emoji_ZWJ_Sequence" => {
                    set.strings.insert("\u{1F468}\u{200D}\u{1F4BB}".to_string());
                    set.strings.insert("\u{1F469}\u{200D}\u{1F680}".to_string());
                }
                _ => {
                    set.strings.insert("\u{1F44B}\u{1F3FD}".to_string());
                }
            }
            return Ok(set);
        }

        let base = match (name, value) {
            ("ASCII", None) => UnicodeSetValue::from_range(0x0000, 0x007F),
            ("ASCII_Hex_Digit" | "AHex", None) => UnicodeSetValue::from_ranges(vec![
                (b'0' as u32, b'9' as u32),
                (b'A' as u32, b'F' as u32),
                (b'a' as u32, b'f' as u32),
            ]),
            ("Hex_Digit" | "Hex", None) => UnicodeSetValue::from_ranges(vec![
                (b'0' as u32, b'9' as u32),
                (b'A' as u32, b'F' as u32),
                (b'a' as u32, b'f' as u32),
                (0xFF10, 0xFF19),
                (0xFF21, 0xFF26),
                (0xFF41, 0xFF46),
            ]),
            ("White_Space" | "WSpace", None) => Self::eval_shorthand(ShorthandClass::Space),
            ("Lowercase" | "Lower" | "Lowercase_Letter" | "Ll", None)
            | ("General_Category" | "gc", Some("Lowercase_Letter" | "Ll")) => {
                UnicodeSetValue::from_ranges(vec![
                    (b'a' as u32, b'z' as u32),
                    (0x00DF, 0x00F6),
                    (0x00F8, 0x00FF),
                    (0x03B1, 0x03C9),
                    (0x0430, 0x044F),
                ])
            }
            ("Uppercase" | "Upper" | "Uppercase_Letter" | "Lu", None)
            | ("General_Category" | "gc", Some("Uppercase_Letter" | "Lu")) => {
                UnicodeSetValue::from_ranges(vec![
                    (b'A' as u32, b'Z' as u32),
                    (0x00C0, 0x00D6),
                    (0x00D8, 0x00DE),
                    (0x0391, 0x03A9),
                    (0x0410, 0x042F),
                ])
            }
            ("Alphabetic" | "Alpha" | "Letter" | "L", None)
            | ("General_Category" | "gc", Some("Letter" | "L")) => UnicodeSetValue::from_ranges(
                vec![
                    (b'A' as u32, b'Z' as u32),
                    (b'a' as u32, b'z' as u32),
                    (0x00C0, 0x00D6),
                    (0x00D8, 0x00F6),
                    (0x00F8, 0x024F),
                    (0x0370, 0x03FF),
                    (0x0400, 0x04FF),
                    (0x3041, 0x3096),
                    (0x30A1, 0x30FA),
                    (0x4E00, 0x9FFF),
                ],
            ),
            ("Decimal_Number" | "Nd" | "Number" | "N", None)
            | ("General_Category" | "gc", Some("Decimal_Number" | "Nd")) => {
                UnicodeSetValue::from_ranges(vec![
                    (b'0' as u32, b'9' as u32),
                    (0x0660, 0x0669),
                    (0x0966, 0x096F),
                    (0xFF10, 0xFF19),
                ])
            }
            ("Script" | "sc" | "Script_Extensions" | "scx", Some("Latin" | "Latn")) => {
                UnicodeSetValue::from_ranges(vec![
                    (b'A' as u32, b'Z' as u32),
                    (b'a' as u32, b'z' as u32),
                    (0x00C0, 0x00D6),
                    (0x00D8, 0x00F6),
                    (0x00F8, 0x024F),
                ])
            }
            ("Script" | "sc" | "Script_Extensions" | "scx", Some("Greek" | "Grek")) => {
                UnicodeSetValue::from_ranges(vec![(0x0370, 0x03FF), (0x1F00, 0x1FFF)])
            }
            ("Script" | "sc" | "Script_Extensions" | "scx", Some("Cyrillic" | "Cyrl")) => {
                UnicodeSetValue::from_ranges(vec![(0x0400, 0x04FF), (0x0500, 0x052F)])
            }
            ("Script" | "sc" | "Script_Extensions" | "scx", Some("Hiragana" | "Hira")) => {
                UnicodeSetValue::from_range(0x3041, 0x3096)
            }
            ("Script" | "sc" | "Script_Extensions" | "scx", Some("Katakana" | "Kana")) => {
                UnicodeSetValue::from_range(0x30A1, 0x30FA)
            }
            ("Script" | "sc" | "Script_Extensions" | "scx", Some("Han" | "Hani")) => {
                UnicodeSetValue::from_range(0x4E00, 0x9FFF)
            }
            ("ID_Start" | "IDS", None) => UnicodeSetValue::from_ranges(
                ID_START_RANGES.iter().copied().collect(),
            ),
            ("ID_Continue" | "IDC", None) => {
                let mut r: Vec<(u32, u32)> = ID_START_RANGES.to_vec();
                r.extend_from_slice(ID_CONTINUE_EXTRA_RANGES);
                UnicodeSetValue::from_ranges(r)
            }
            _ => {
                let label = match value {
                    Some(v) => format!("{name}={v}"),
                    None => name.to_string(),
                };
                return Err(UnicodeSetError::UnknownUnicodeProperty { property: label });
            }
        };

        if negated {
            base.complement()
        } else {
            Ok(base)
        }
    }
}

impl Default for UnicodeSetEvaluator {
    fn default() -> Self {
        Self::new()
    }
}

/// Error returned by `DuplicateNamedGroupValidator`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamedGroupError {
    DuplicateGroupInSameAlternative { name: String, offset: usize },
    InvalidGroupName { name: String, offset: usize },
    UndefinedBackreference { name: String, offset: usize },
    UnmatchedParenthesis { offset: usize },
}

/// Summary of validated named capture groups in a RegExp pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedGroupAnalysis {
    /// Map from group name to all 1-based capture group indices sharing that name.
    pub group_indices: BTreeMap<String, Vec<usize>>,
    /// Total number of capturing groups in the pattern.
    pub total_captures: usize,
    /// All `\k<name>` backreferences validated in the pattern.
    pub backreferences: Vec<String>,
}

/// ES2025 Duplicate Named Capture Groups Validator (`(?<x>a)|(?<x>b)`).
///
/// Validates that:
/// - Two named capturing groups with the same name may coexist if and only if they
///   appear in distinct alternatives of an enclosing `|` disjunction.
/// - Two named capturing groups with the same name in the same alternative (sequential
///   or nested without a separating `|`) are rejected as a SyntaxError.
/// - Every `\k<name>` backreference resolves to at least one declared group name.
pub struct DuplicateNamedGroupValidator;

impl DuplicateNamedGroupValidator {
    /// Validates a RegExp pattern for ES2025 duplicate named capture group scoping.
    pub fn validate(pattern: &str) -> Result<NamedGroupAnalysis, NamedGroupError> {
        let bytes = pattern.as_bytes();
        let mut pos = 0usize;
        let mut capture_count = 0usize;
        let mut group_indices: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut backreferences = Vec::new();

        let _ = Self::parse_disjunction(
            pattern,
            bytes,
            &mut pos,
            false,
            &mut capture_count,
            &mut group_indices,
            &mut backreferences,
        )?;

        for name in &backreferences {
            if !group_indices.contains_key(name) {
                return Err(NamedGroupError::UndefinedBackreference {
                    name: name.clone(),
                    offset: 0,
                });
            }
        }

        Ok(NamedGroupAnalysis {
            group_indices,
            total_captures: capture_count,
            backreferences,
        })
    }

    /// Parses a disjunction `Alt1 | Alt2 | ...` and returns the union of all group names
    /// declared across its alternatives.
    fn parse_disjunction(
        pattern: &str,
        bytes: &[u8],
        pos: &mut usize,
        expect_close_paren: bool,
        capture_count: &mut usize,
        group_indices: &mut BTreeMap<String, Vec<usize>>,
        backreferences: &mut Vec<String>,
    ) -> Result<HashSet<String>, NamedGroupError> {
        let mut union_names: HashSet<String> = HashSet::new();
        let mut current_alt_names: HashSet<String> = HashSet::new();

        while *pos < bytes.len() {
            let b = bytes[*pos];
            match b {
                b'\\' => {
                    *pos += 1;
                    if *pos < bytes.len() {
                        if bytes[*pos] == b'k' && *pos + 1 < bytes.len() && bytes[*pos + 1] == b'<'
                        {
                            let start = *pos + 2;
                            if let Some(end_rel) = pattern[start..].find('>') {
                                let name = pattern[start..start + end_rel].to_string();
                                backreferences.push(name);
                                *pos = start + end_rel + 1;
                                continue;
                            }
                        }
                        let ch = pattern[*pos..].chars().next().unwrap_or('\0');
                        *pos += ch.len_utf8();
                    }
                }
                b'[' => {
                    // Skip character class (respecting nested classes in /v and escapes)
                    Self::skip_char_class(pattern, bytes, pos);
                }
                b'|' => {
                    union_names.extend(current_alt_names.drain());
                    *pos += 1;
                }
                b')' => {
                    if !expect_close_paren {
                        return Err(NamedGroupError::UnmatchedParenthesis { offset: *pos });
                    }
                    *pos += 1;
                    union_names.extend(current_alt_names);
                    return Ok(union_names);
                }
                b'(' => {
                    let group_start = *pos;
                    *pos += 1;
                    let mut declared_name: Option<String> = None;

                    if *pos < bytes.len() && bytes[*pos] == b'?' {
                        *pos += 1;
                        if *pos < bytes.len() {
                            match bytes[*pos] {
                                b':' | b'=' | b'!' => {
                                    *pos += 1;
                                }
                                b'<' => {
                                    *pos += 1;
                                    if *pos < bytes.len()
                                        && (bytes[*pos] == b'=' || bytes[*pos] == b'!')
                                    {
                                        // Lookbehind `(?<=` or `(?<!`
                                        *pos += 1;
                                    } else {
                                        // Named capture group `(?<Name>...)`
                                        let name_start = *pos;
                                        let Some(gt_rel) = pattern[name_start..].find('>') else {
                                            return Err(NamedGroupError::InvalidGroupName {
                                                name: pattern[name_start..].to_string(),
                                                offset: group_start,
                                            });
                                        };
                                        let name = &pattern[name_start..name_start + gt_rel];
                                        if name.is_empty()
                                            || !EsIdentifierValidator::is_valid_identifier_name(name)
                                        {
                                            return Err(NamedGroupError::InvalidGroupName {
                                                name: name.to_string(),
                                                offset: group_start,
                                            });
                                        }
                                        *capture_count += 1;
                                        group_indices
                                            .entry(name.to_string())
                                            .or_default()
                                            .push(*capture_count);
                                        declared_name = Some(name.to_string());
                                        *pos = name_start + gt_rel + 1;
                                    }
                                }
                                _ => {
                                    // Modifiers group like `(?i:...)`
                                    while *pos < bytes.len()
                                        && bytes[*pos] != b':'
                                        && bytes[*pos] != b')'
                                    {
                                        *pos += 1;
                                    }
                                    if *pos < bytes.len() && bytes[*pos] == b':' {
                                        *pos += 1;
                                    }
                                }
                            }
                        }
                    } else {
                        // Unnamed capturing group
                        *capture_count += 1;
                    }

                    if let Some(ref name) = declared_name {
                        if !current_alt_names.insert(name.clone()) {
                            return Err(NamedGroupError::DuplicateGroupInSameAlternative {
                                name: name.clone(),
                                offset: group_start,
                            });
                        }
                    }

                    let inner_names = Self::parse_disjunction(
                        pattern,
                        bytes,
                        pos,
                        true,
                        capture_count,
                        group_indices,
                        backreferences,
                    )?;

                    for inner_name in inner_names {
                        if !current_alt_names.insert(inner_name.clone()) {
                            return Err(NamedGroupError::DuplicateGroupInSameAlternative {
                                name: inner_name,
                                offset: group_start,
                            });
                        }
                    }
                }
                _ => {
                    let ch = pattern[*pos..].chars().next().unwrap_or('\0');
                    *pos += ch.len_utf8();
                }
            }
        }

        if expect_close_paren {
            return Err(NamedGroupError::UnmatchedParenthesis { offset: *pos });
        }
        union_names.extend(current_alt_names);
        Ok(union_names)
    }

    fn skip_char_class(pattern: &str, bytes: &[u8], pos: &mut usize) {
        let mut depth = 0usize;
        while *pos < bytes.len() {
            match bytes[*pos] {
                b'\\' => {
                    *pos += 1;
                    if *pos < bytes.len() {
                        let ch = pattern[*pos..].chars().next().unwrap_or('\0');
                        *pos += ch.len_utf8();
                    }
                }
                b'[' => {
                    depth += 1;
                    *pos += 1;
                }
                b']' => {
                    *pos += 1;
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return;
                    }
                }
                _ => {
                    let ch = pattern[*pos..].chars().next().unwrap_or('\0');
                    *pos += ch.len_utf8();
                }
            }
        }
    }
}

/// ES2025 §22.2.5.1 `RegExp.escape(S)` implementation.
///
/// Escapes any string so that it can be safely embedded inside a `RegExp` pattern
/// (including `/u` and `/v` character classes, quantifiers, and surrounding escapes).
pub struct RegExpEscape;

impl RegExpEscape {
    /// Escapes a Rust UTF-8 string per ES2025 `RegExp.escape(S)`.
    pub fn escape(input: &str) -> String {
        let mut out = String::with_capacity(input.len() + 8);
        for (idx, ch) in input.chars().enumerate() {
            if idx == 0 && ch.is_ascii_alphanumeric() {
                push_regexp_hex_escape(&mut out, ch as u32);
            } else {
                encode_for_regexp_escape(&mut out, ch);
            }
        }
        out
    }

    /// Escapes a raw UTF-16 code unit sequence per ES2025 `RegExp.escape(S)`,
    /// additionally escaping lone UTF-16 surrogates (`0xD800..=0xDFFF`) as `\uXXXX`.
    pub fn escape_utf16(units: &[u16]) -> String {
        let mut out = String::with_capacity(units.len() + 8);
        let mut i = 0;
        let mut is_first = true;

        while i < units.len() {
            let cu = units[i];
            // Check for valid surrogate pair
            if (0xD800..=0xDBFF).contains(&cu) && i + 1 < units.len() {
                let lo = units[i + 1];
                if (0xDC00..=0xDFFF).contains(&lo) {
                    let cp = 0x10000 + (((cu as u32 - 0xD800) << 10) | (lo as u32 - 0xDC00));
                    if let Some(ch) = char::from_u32(cp) {
                        out.push(ch);
                    }
                    is_first = false;
                    i += 2;
                    continue;
                }
            }
            // Lone surrogate -> `\uXXXX` (lowercase hex)
            if (0xD800..=0xDFFF).contains(&cu) {
                push_regexp_unicode_escape(&mut out, cu as u32);
                is_first = false;
                i += 1;
                continue;
            }
            if let Some(ch) = char::from_u32(cu as u32) {
                if is_first && ch.is_ascii_alphanumeric() {
                    push_regexp_hex_escape(&mut out, ch as u32);
                } else {
                    encode_for_regexp_escape(&mut out, ch);
                }
            }
            is_first = false;
            i += 1;
        }

        out
    }
}

fn encode_for_regexp_escape(out: &mut String, ch: char) {
    match ch {
        // SyntaxCharacter + '/'
        '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
        | '/' => {
            out.push('\\');
            out.push(ch);
        }
        // ControlEscape
        '\t' => out.push_str("\\t"),
        '\n' => out.push_str("\\n"),
        '\u{000B}' => out.push_str("\\v"),
        '\u{000C}' => out.push_str("\\f"),
        '\r' => out.push_str("\\r"),
        // OtherPunctuators
        ',' | '-' | '=' | '<' | '>' | '#' | '&' | '!' | '%' | ':' | ';' | '@' | '~' | '\''
        | '`' | '"' => {
            push_regexp_hex_escape(out, ch as u32);
        }
        c if is_es_whitespace_or_line_terminator(c) => {
            let cp = c as u32;
            if cp < 0x100 {
                push_regexp_hex_escape(out, cp);
            } else {
                push_regexp_unicode_escape(out, cp);
            }
        }
        other => out.push(other),
    }
}

fn push_regexp_hex_escape(out: &mut String, cp: u32) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push_str("\\x");
    out.push(HEX[((cp >> 4) & 0x0F) as usize] as char);
    out.push(HEX[(cp & 0x0F) as usize] as char);
}

fn push_regexp_unicode_escape(out: &mut String, cp: u32) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push_str("\\u");
    out.push(HEX[((cp >> 12) & 0x0F) as usize] as char);
    out.push(HEX[((cp >> 8) & 0x0F) as usize] as char);
    out.push(HEX[((cp >> 4) & 0x0F) as usize] as char);
    out.push(HEX[(cp & 0x0F) as usize] as char);
}


// ============================================================================
// E-16: ES2025/2026 Built-Ins (Math.sumPrecise, Promise.try, Error.isError,
//       Object.groupBy / Map.groupBy, Array.fromAsync)
// ============================================================================

/// Error returned by `Math.sumPrecise` when an iterable yields a non-Number value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SumPreciseError {
    NotANumber { index: usize, value_desc: String },
}

impl fmt::Display for SumPreciseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotANumber { index, value_desc } => {
                write!(
                    f,
                    "TypeError: Math.sumPrecise element at index {index} is not a Number ({value_desc})"
                )
            }
        }
    }
}

impl std::error::Error for SumPreciseError {}

/// Shewchuk adaptive floating-point expansion for exact error-free summation.
///
/// Maintains a non-overlapping sequence of `f64` components ordered by
/// increasing magnitude whose exact mathematical sum equals the sum of all
/// finite values added so far (provided intermediate sums do not overflow
/// `f64::MAX`).
#[derive(Debug, Clone, Default)]
pub struct ShewchukExpansion {
    components: Vec<f64>,
}

impl ShewchukExpansion {
    /// Creates an empty Shewchuk expansion representing `0.0`.
    pub fn new() -> Self {
        Self {
            components: Vec::new(),
        }
    }

    /// Error-free transformation `a + b = s + e` (Knuth's `TwoSum`).
    #[inline]
    pub fn two_sum(a: f64, b: f64) -> (f64, f64) {
        let s = a + b;
        let b_virtual = s - a;
        let a_virtual = s - b_virtual;
        let b_roundoff = b - b_virtual;
        let a_roundoff = a - a_virtual;
        let e = a_roundoff + b_roundoff;
        (s, e)
    }

    /// Error-free transformation `a + b = s + e` assuming `|a| >= |b|` (Dekker's `FastTwoSum`).
    #[inline]
    pub fn fast_two_sum(a: f64, b: f64) -> (f64, f64) {
        let s = a + b;
        let e = b - (s - a);
        (s, e)
    }

    /// Adds a single finite `f64` value into the expansion without rounding loss.
    pub fn grow(&mut self, value: f64) {
        if value == 0.0 {
            return;
        }
        let mut q = value;
        let mut write = 0usize;
        for i in 0..self.components.len() {
            let e = self.components[i];
            let (sum, err) = Self::two_sum(q, e);
            q = sum;
            if err != 0.0 {
                self.components[write] = err;
                write += 1;
            }
        }
        self.components.truncate(write);
        if q != 0.0 {
            self.components.push(q);
        }
    }

    /// Compresses the expansion to reduce component count while preserving its
    /// exact mathematical sum (Shewchuk's `Compress` algorithm).
    pub fn compress(&mut self) {
        let n = self.components.len();
        if n <= 1 {
            return;
        }
        let mut q = self.components[n - 1];
        let mut bottom = n - 1;
        for i in (0..n - 1).rev() {
            let (hi, lo) = Self::fast_two_sum(q, self.components[i]);
            if lo != 0.0 {
                self.components[bottom] = hi;
                bottom -= 1;
                q = lo;
            } else {
                q = hi;
            }
        }
        self.components[bottom] = q;

        let mut top = 0usize;
        for i in (bottom + 1)..n {
            let (hi, lo) = Self::fast_two_sum(self.components[i], q);
            if lo != 0.0 {
                self.components[top] = lo;
                top += 1;
            }
            q = hi;
        }
        self.components[top] = q;
        self.components.truncate(top + 1);
    }

    /// Returns the number of non-zero components currently stored.
    pub fn len(&self) -> usize {
        self.components.len()
    }

    /// Returns `true` if the expansion has no non-zero components.
    pub fn is_empty(&self) -> bool {
        self.components.is_empty()
    }

    /// Returns a slice of the internal non-overlapping components.
    pub fn components(&self) -> &[f64] {
        &self.components
    }

    /// Rounds the exact sum of the expansion to the nearest IEEE 754 `f64`
    /// using round-to-nearest-ties-to-even.
    pub fn to_rounded_f64(&self) -> f64 {
        if self.components.is_empty() {
            return 0.0;
        }
        let mut copy = self.clone();
        copy.compress();
        let len = copy.components.len();
        if len == 0 {
            return 0.0;
        }
        if len == 1 {
            return copy.components[0];
        }
        // After compression, `hi = components[len - 1]` is the leading term and
        // `lo = components[len - 2]` has strictly smaller magnitude. To ensure
        // exact ties-to-even when `lo` is an exact half-ULP of `hi` and there
        // are additional trailing terms, adjust `lo` by a tiny sticky nudge in
        // the direction of the remaining tail if needed.
        let hi = copy.components[len - 1];
        let mut lo = copy.components[len - 2];
        if len >= 3 {
            let tail = copy.components[len - 3];
            if tail != 0.0 {
                // Check if `hi + lo` is an exact tie (half-ULP) that could be
                // broken by the sign of `tail`.
                let (s, e) = Self::two_sum(hi, lo);
                if e == lo && (hi + (lo * 2.0)) != hi {
                    // `lo` was half-ULP or smaller and did not move `hi`; if
                    // `lo` and `tail` have the same sign, nudging `lo` away
                    // from zero breaks the tie in the direction of `tail`.
                    if lo.signum() == tail.signum() {
                        lo = next_toward_infinity(lo);
                    } else {
                        lo = next_toward_zero(lo);
                    }
                    let _ = s;
                }
            }
        }
        hi + lo
    }
}

#[inline]
fn next_toward_infinity(x: f64) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let bits = x.to_bits();
    let next_bits = if x > 0.0 { bits + 1 } else { bits + 1 };
    f64::from_bits(next_bits)
}

#[inline]
fn next_toward_zero(x: f64) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let bits = x.to_bits();
    let mag = bits & 0x7FFF_FFFF_FFFF_FFFF;
    if mag == 0 {
        return 0.0;
    }
    f64::from_bits(bits - 1)
}

/// Exact fixed-point binary superaccumulator spanning the entire IEEE 754
/// `f64` exponent range (`2^-1074` through `2^1023`, plus headroom for
/// summing millions of `f64::MAX` values without overflow).
///
/// Uses signed two's-complement multi-word arithmetic over `SUPER_ACC_WORDS`
/// 64-bit limbs (`SUPER_ACC_WORDS * 64 = 2304` bits, where bit 0 represents
/// `2^-1074`).
#[derive(Debug, Clone)]
pub struct ExactSuperAccumulator {
    /// Positive and negative magnitudes accumulated separately to keep
    /// limb addition carry-only and trivially verifiable, then subtracted
    /// once at final rounding.
    pos: [u64; Self::WORDS],
    neg: [u64; Self::WORDS],
    has_nonzero: bool,
}

impl ExactSuperAccumulator {
    /// Minimum unbiased binary exponent of an IEEE 754 `f64` subnormal (`2^-1074`).
    const MIN_EXP: i32 = -1074;
    /// Number of 64-bit limbs: `36 * 64 = 2304` bits, covering `2^-1074..2^1229`.
    const WORDS: usize = 36;

    /// Creates a zero-initialized superaccumulator.
    pub fn new() -> Self {
        Self {
            pos: [0u64; Self::WORDS],
            neg: [0u64; Self::WORDS],
            has_nonzero: false,
        }
    }

    /// Adds any finite `f64` exactly into the superaccumulator.
    pub fn add_finite(&mut self, x: f64) {
        debug_assert!(x.is_finite());
        if x == 0.0 {
            return;
        }
        let bits = x.to_bits();
        let negative = (bits >> 63) != 0;
        let exp_bits = ((bits >> 52) & 0x7FF) as i32;
        let frac = bits & 0x000F_FFFF_FFFF_FFFF;

        let (mantissa, exp) = if exp_bits == 0 {
            // Subnormal: value = frac * 2^-1074
            (frac, Self::MIN_EXP)
        } else {
            // Normal: value = (2^52 + frac) * 2^(exp_bits - 1023 - 52)
            ((1u64 << 52) | frac, exp_bits - 1075)
        };

        let bit_pos = (exp - Self::MIN_EXP) as usize;
        let word_idx = bit_pos / 64;
        let bit_shift = bit_pos % 64;

        let target = if negative { &mut self.neg } else { &mut self.pos };
        let lo = mantissa << bit_shift;
        let hi = if bit_shift == 0 {
            0
        } else {
            mantissa >> (64 - bit_shift)
        };

        let (sum0, c0) = target[word_idx].overflowing_add(lo);
        target[word_idx] = sum0;
        let mut carry = if c0 { 1u64 } else { 0u64 };

        if word_idx + 1 < Self::WORDS {
            let (sum1, c1) = target[word_idx + 1].overflowing_add(hi);
            let (sum2, c2) = sum1.overflowing_add(carry);
            target[word_idx + 1] = sum2;
            carry = (if c1 { 1 } else { 0 }) + (if c2 { 1 } else { 0 });
            let mut idx = word_idx + 2;
            while carry != 0 && idx < Self::WORDS {
                let (s, c) = target[idx].overflowing_add(carry);
                target[idx] = s;
                carry = if c { 1 } else { 0 };
                idx += 1;
            }
        }

        self.has_nonzero = true;
    }

    /// Rounds the exact accumulated sum to IEEE 754 `f64` using
    /// round-to-nearest-ties-to-even. Returns `None` if the exact sum is zero
    /// (allowing the caller to choose `+0.0` vs `-0.0` per ES spec).
    pub fn to_rounded_f64(&self) -> Option<f64> {
        if !self.has_nonzero {
            return None;
        }
        // Compare `pos` and `neg` from most-significant word down.
        let mut cmp = std::cmp::Ordering::Equal;
        for i in (0..Self::WORDS).rev() {
            if self.pos[i] != self.neg[i] {
                cmp = self.pos[i].cmp(&self.neg[i]);
                break;
            }
        }
        let (is_neg, big, small) = match cmp {
            std::cmp::Ordering::Equal => return None,
            std::cmp::Ordering::Greater => (false, &self.pos, &self.neg),
            std::cmp::Ordering::Less => (true, &self.neg, &self.pos),
        };

        // Compute `diff = big - small`.
        let mut diff = [0u64; Self::WORDS];
        let mut borrow = 0u64;
        for i in 0..Self::WORDS {
            let (d1, b1) = big[i].overflowing_sub(small[i]);
            let (d2, b2) = d1.overflowing_sub(borrow);
            diff[i] = d2;
            borrow = (if b1 { 1 } else { 0 }) + (if b2 { 1 } else { 0 });
        }

        // Find highest set bit in `diff`.
        let mut top_word = Self::WORDS;
        for i in (0..Self::WORDS).rev() {
            if diff[i] != 0 {
                top_word = i;
                break;
            }
        }
        if top_word == Self::WORDS {
            return None;
        }

        let leading_bit_in_word = 63 - diff[top_word].leading_zeros() as usize;
        let msb_bit_pos = top_word * 64 + leading_bit_in_word;
        // Mathematical exponent of the MSB is `msb_bit_pos + MIN_EXP`.
        let msb_exp = msb_bit_pos as i32 + Self::MIN_EXP;

        let sign_bit: u64 = if is_neg { 1u64 << 63 } else { 0 };

        // Check overflow above f64::MAX (msb_exp >= 1024 -> infinity).
        if msb_exp >= 1024 {
            return Some(f64::from_bits(sign_bit | (0x7FFu64 << 52)));
        }

        // Subnormal result: msb_exp < -1022.
        if msb_exp < -1022 {
            // Every bit at position `0..52` directly corresponds to `2^-1074..2^-1023`.
            // Since `msb_bit_pos < 52`, there are no bits below bit 0, so the
            // subnormal is already exact!
            let frac = diff[0] & 0x000F_FFFF_FFFF_FFFF;
            return Some(f64::from_bits(sign_bit | frac));
        }

        // Normal result: extract 53-bit significand starting at `msb_bit_pos`,
        // plus round bit (at `msb_bit_pos - 53`) and sticky bit (any bit below that).
        let lsb_bit_pos = msb_bit_pos as isize - 52;
        let mut sig: u64;
        let mut round_bit = false;
        let mut sticky_bit = false;

        if lsb_bit_pos <= 0 {
            // Exact: all bits fit inside the 53-bit significand.
            sig = Self::extract_u64_at(&diff, 0) << (-lsb_bit_pos as usize);
        } else {
            let lsb = lsb_bit_pos as usize;
            sig = Self::extract_u64_at(&diff, lsb) & ((1u64 << 53) - 1);
            let round_pos = lsb - 1;
            round_bit = Self::get_bit(&diff, round_pos);
            if round_pos > 0 {
                sticky_bit = Self::any_bit_below(&diff, round_pos);
            }
        }

        // Round-to-nearest, ties-to-even.
        let round_up = round_bit && (sticky_bit || (sig & 1) == 1);
        let mut exp_unbiased = msb_exp;
        if round_up {
            sig += 1;
            if sig == (1u64 << 53) {
                sig >>= 1;
                exp_unbiased += 1;
            }
        }

        if exp_unbiased >= 1024 {
            return Some(f64::from_bits(sign_bit | (0x7FFu64 << 52)));
        }

        let biased_exp = (exp_unbiased + 1023) as u64;
        let frac = sig & 0x000F_FFFF_FFFF_FFFF;
        Some(f64::from_bits(sign_bit | (biased_exp << 52) | frac))
    }

    #[inline]
    fn get_bit(words: &[u64; Self::WORDS], bit_pos: usize) -> bool {
        let w = bit_pos / 64;
        let b = bit_pos % 64;
        w < Self::WORDS && ((words[w] >> b) & 1) != 0
    }

    #[inline]
    fn extract_u64_at(words: &[u64; Self::WORDS], bit_pos: usize) -> u64 {
        let w = bit_pos / 64;
        let b = bit_pos % 64;
        if w >= Self::WORDS {
            return 0;
        }
        let lo = words[w] >> b;
        let hi = if b == 0 || w + 1 >= Self::WORDS {
            0
        } else {
            words[w + 1] << (64 - b)
        };
        lo | hi
    }

    #[inline]
    fn any_bit_below(words: &[u64; Self::WORDS], bit_pos: usize) -> bool {
        let w = bit_pos / 64;
        let b = bit_pos % 64;
        for word in words.iter().take(w.min(Self::WORDS)) {
            if *word != 0 {
                return true;
            }
        }
        if w < Self::WORDS && b > 0 {
            let mask = (1u64 << b) - 1;
            if (words[w] & mask) != 0 {
                return true;
            }
        }
        false
    }
}

impl Default for ExactSuperAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

/// TC39 ES2026 `Math.sumPrecise(items)` exact floating-point summation engine.
///
/// Uses `ShewchukExpansion` on the fast path (when all magnitudes are below
/// `2^900`) and seamlessly upgrades to `ExactSuperAccumulator` whenever
/// extreme magnitudes could cause intermediate `two_sum` overflow, ensuring
/// exact IEEE 754 rounding for all finite inputs (including `[1e20, 1, -1e20] === 1`
/// and `[1e308, 1e308, -1e308, -1e308] === 0`).
#[derive(Debug, Clone)]
pub struct MathSumPrecise {
    shewchuk: ShewchukExpansion,
    super_acc: Option<ExactSuperAccumulator>,
    saw_pos_inf: bool,
    saw_neg_inf: bool,
    saw_nan: bool,
    minus_zero: bool,
    count: usize,
}

impl MathSumPrecise {
    /// Threshold above which we promote to `ExactSuperAccumulator` so
    /// intermediate `ShewchukExpansion::two_sum` calls can never overflow.
    const SAFE_SHEWCHUK_LIMIT: f64 = 1e270;

    /// Creates a new `Math.sumPrecise` accumulator.
    pub fn new() -> Self {
        Self {
            shewchuk: ShewchukExpansion::new(),
            super_acc: None,
            saw_pos_inf: false,
            saw_neg_inf: false,
            saw_nan: false,
            minus_zero: true,
            count: 0,
        }
    }

    /// Feeds one `f64` value into the accumulator.
    pub fn push(&mut self, x: f64) {
        self.count += 1;
        if x.is_nan() {
            self.saw_nan = true;
            return;
        }
        if x.is_infinite() {
            if x.is_sign_positive() {
                self.saw_pos_inf = true;
            } else {
                self.saw_neg_inf = true;
            }
            return;
        }
        if x == 0.0 {
            if !x.is_sign_negative() {
                self.minus_zero = false;
            }
            return;
        }

        // Non-zero finite value.
        self.minus_zero = false;

        if let Some(ref mut acc) = self.super_acc {
            acc.add_finite(x);
            return;
        }

        if x.abs() >= Self::SAFE_SHEWCHUK_LIMIT || self.shewchuk.len() >= 64 {
            let mut acc = ExactSuperAccumulator::new();
            for &c in self.shewchuk.components() {
                acc.add_finite(c);
            }
            acc.add_finite(x);
            self.super_acc = Some(acc);
            self.shewchuk = ShewchukExpansion::new();
        } else {
            self.shewchuk.grow(x);
        }
    }

    /// Finalizes and returns the exact `Math.sumPrecise` result.
    pub fn finish(&self) -> f64 {
        if self.saw_nan || (self.saw_pos_inf && self.saw_neg_inf) {
            return f64::NAN;
        }
        if self.saw_pos_inf {
            return f64::INFINITY;
        }
        if self.saw_neg_inf {
            return f64::NEG_INFINITY;
        }
        if self.count == 0 || self.minus_zero {
            return -0.0;
        }
        if let Some(ref acc) = self.super_acc {
            return acc.to_rounded_f64().unwrap_or(0.0);
        }
        let val = self.shewchuk.to_rounded_f64();
        if val == 0.0 {
            0.0
        } else {
            val
        }
    }

    /// Returns the number of elements fed into this accumulator.
    pub fn count(&self) -> usize {
        self.count
    }

    /// Convenience helper: computes `Math.sumPrecise` over a slice of `f64`.
    pub fn sum_slice(items: &[f64]) -> f64 {
        let mut acc = Self::new();
        for &v in items {
            acc.push(v);
        }
        acc.finish()
    }

    /// Convenience helper: computes `Math.sumPrecise` over any `IntoIterator<Item = f64>`.
    pub fn sum_iter<I: IntoIterator<Item = f64>>(iter: I) -> f64 {
        let mut acc = Self::new();
        for v in iter {
            acc.push(v);
        }
        acc.finish()
    }

    /// Spec-compliant `Math.sumPrecise` over `ConformanceValue` elements:
    /// rejects any non-Number element with `SumPreciseError::NotANumber`.
    pub fn sum_values(items: &[ConformanceValue]) -> Result<f64, SumPreciseError> {
        let mut acc = Self::new();
        for (index, item) in items.iter().enumerate() {
            match item {
                ConformanceValue::Number(n) => acc.push(*n),
                other => {
                    return Err(SumPreciseError::NotANumber {
                        index,
                        value_desc: other.to_property_key(),
                    });
                }
            }
        }
        Ok(acc.finish())
    }
}

impl Default for MathSumPrecise {
    fn default() -> Self {
        Self::new()
    }
}

/// Identifier for a managed Promise inside `PromiseTryCoordinator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PromiseId(pub u64);

/// Lifecycle state of an ECMAScript Promise.
#[derive(Debug, Clone, PartialEq)]
pub enum PromiseState {
    Pending,
    Fulfilled(ConformanceValue),
    Rejected(ConformanceValue),
}

/// Handle returned by ES2024 `Promise.withResolvers()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromiseWithResolvers {
    pub promise: PromiseId,
    pub resolve_capability_id: u64,
    pub reject_capability_id: u64,
}

/// Outcome of a synchronous `Promise.try` callback.
#[derive(Debug, Clone)]
pub enum PromiseTryOutcome {
    Value(ConformanceValue),
    AdoptPromise(PromiseId),
    Throw(ConformanceValue),
}

enum ReactionHandler {
    Identity,
    Thrower,
    Callback(Box<dyn FnOnce(ConformanceValue) -> PromiseTryOutcome>),
}

struct PromiseReaction {
    target: PromiseId,
    on_fulfilled: ReactionHandler,
    on_rejected: ReactionHandler,
}

struct PromiseRecord {
    realm: RealmId,
    state: PromiseState,
    is_handled: bool,
    reactions: Vec<PromiseReaction>,
}

struct MicrotaskJob {
    target: PromiseId,
    is_rejection: bool,
    argument: ConformanceValue,
    handler: ReactionHandler,
}

/// ES2025 `Promise.try` & ES2024 `Promise.withResolvers` microtask coordinator.
///
/// Manages promise creation, synchronous exception capture (`Promise.try`),
/// promise adoption (including self-resolution `TypeError`), `then`/`catch`
/// chaining, FIFO microtask draining, and unhandled rejection tracking.
pub struct PromiseTryCoordinator {
    next_promise_id: u64,
    next_capability_id: u64,
    promises: HashMap<PromiseId, PromiseRecord>,
    capabilities: HashMap<u64, (PromiseId, bool)>,
    microtasks: VecDeque<MicrotaskJob>,
}

impl PromiseTryCoordinator {
    /// Creates an empty promise/microtask coordinator.
    pub fn new() -> Self {
        Self {
            next_promise_id: 1,
            next_capability_id: 1,
            promises: HashMap::new(),
            capabilities: HashMap::new(),
            microtasks: VecDeque::new(),
        }
    }

    /// ES2024 §27.2.4.8 `Promise.withResolvers()`.
    pub fn with_resolvers(&mut self, realm: RealmId) -> PromiseWithResolvers {
        let promise = PromiseId(self.next_promise_id);
        self.next_promise_id += 1;

        let resolve_capability_id = self.next_capability_id;
        self.next_capability_id += 1;
        let reject_capability_id = self.next_capability_id;
        self.next_capability_id += 1;

        self.promises.insert(
            promise,
            PromiseRecord {
                realm,
                state: PromiseState::Pending,
                is_handled: false,
                reactions: Vec::new(),
            },
        );
        self.capabilities
            .insert(resolve_capability_id, (promise, false));
        self.capabilities
            .insert(reject_capability_id, (promise, true));

        PromiseWithResolvers {
            promise,
            resolve_capability_id,
            reject_capability_id,
        }
    }

    /// Invokes a `resolve` or `reject` capability returned by `with_resolvers`.
    /// Subsequent invocations on an already-settled promise are silently ignored
    /// per ECMAScript `CreateResolvingFunctions`.
    pub fn invoke_capability(&mut self, capability_id: u64, value: ConformanceValue) -> bool {
        let Some(&(promise_id, is_reject)) = self.capabilities.get(&capability_id) else {
            return false;
        };
        if is_reject {
            self.reject_promise(promise_id, value)
        } else {
            self.fulfill_promise(promise_id, value)
        }
    }

    /// ES2025 `Promise.try(callbackfn, ...args)` — synchronously executes
    /// `callbackfn(args)`, converting a return value into a fulfilled promise,
    /// an adopted `PromiseId` into a linked promise, and any synchronous throw
    /// into a rejected promise.
    pub fn promise_try<F>(
        &mut self,
        realm: RealmId,
        args: &[ConformanceValue],
        callback: F,
    ) -> PromiseId
    where
        F: FnOnce(&[ConformanceValue]) -> PromiseTryOutcome,
    {
        let resolvers = self.with_resolvers(realm);
        match callback(args) {
            PromiseTryOutcome::Value(val) => {
                self.fulfill_promise(resolvers.promise, val);
            }
            PromiseTryOutcome::AdoptPromise(inner) => {
                self.adopt_promise(resolvers.promise, inner);
            }
            PromiseTryOutcome::Throw(err) => {
                self.reject_promise(resolvers.promise, err);
            }
        }
        resolvers.promise
    }

    /// Resolves `target` by adopting the eventual state of `inner`.
    /// Self-resolution (`target == inner`) rejects `target` with a `TypeError`.
    pub fn adopt_promise(&mut self, target: PromiseId, inner: PromiseId) {
        if target == inner {
            let realm = self
                .promises
                .get(&target)
                .map(|r| r.realm)
                .unwrap_or(RealmId(0));
            let err = ConformanceValue::Error {
                id: target.0,
                realm,
                kind: ErrorBrandKind::TypeError,
                name: "TypeError".to_string(),
                message: "Chaining cycle detected for promise".to_string(),
                cause: None,
            };
            self.reject_promise(target, err);
            return;
        }
        let reaction = PromiseReaction {
            target,
            on_fulfilled: ReactionHandler::Identity,
            on_rejected: ReactionHandler::Thrower,
        };
        self.attach_reaction(inner, reaction);
    }

    /// Attaches `then` fulfillment/rejection handlers and returns the derived promise.
    pub fn then<F, R>(
        &mut self,
        source: PromiseId,
        on_fulfilled: Option<F>,
        on_rejected: Option<R>,
    ) -> PromiseId
    where
        F: FnOnce(ConformanceValue) -> PromiseTryOutcome + 'static,
        R: FnOnce(ConformanceValue) -> PromiseTryOutcome + 'static,
    {
        let realm = self
            .promises
            .get(&source)
            .map(|r| r.realm)
            .unwrap_or(RealmId(0));
        let derived = self.with_resolvers(realm).promise;
        let reaction = PromiseReaction {
            target: derived,
            on_fulfilled: match on_fulfilled {
                Some(f) => ReactionHandler::Callback(Box::new(f)),
                None => ReactionHandler::Identity,
            },
            on_rejected: match on_rejected {
                Some(r) => ReactionHandler::Callback(Box::new(r)),
                None => ReactionHandler::Thrower,
            },
        };
        self.attach_reaction(source, reaction);
        derived
    }

    /// Fulfills a pending promise with `value` and schedules any waiting reactions.
    pub fn fulfill_promise(&mut self, id: PromiseId, value: ConformanceValue) -> bool {
        let Some(rec) = self.promises.get_mut(&id) else {
            return false;
        };
        if !matches!(rec.state, PromiseState::Pending) {
            return false;
        }
        rec.state = PromiseState::Fulfilled(value.clone());
        let reactions = std::mem::take(&mut rec.reactions);
        for reaction in reactions {
            self.microtasks.push_back(MicrotaskJob {
                target: reaction.target,
                is_rejection: false,
                argument: value.clone(),
                handler: reaction.on_fulfilled,
            });
        }
        true
    }

    /// Rejects a pending promise with `reason` and schedules any waiting reactions.
    pub fn reject_promise(&mut self, id: PromiseId, reason: ConformanceValue) -> bool {
        let Some(rec) = self.promises.get_mut(&id) else {
            return false;
        };
        if !matches!(rec.state, PromiseState::Pending) {
            return false;
        }
        rec.state = PromiseState::Rejected(reason.clone());
        let reactions = std::mem::take(&mut rec.reactions);
        for reaction in reactions {
            self.microtasks.push_back(MicrotaskJob {
                target: reaction.target,
                is_rejection: true,
                argument: reason.clone(),
                handler: reaction.on_rejected,
            });
        }
        true
    }

    fn attach_reaction(&mut self, source: PromiseId, reaction: PromiseReaction) {
        let Some(rec) = self.promises.get_mut(&source) else {
            return;
        };
        rec.is_handled = true;
        match &rec.state {
            PromiseState::Pending => {
                rec.reactions.push(reaction);
            }
            PromiseState::Fulfilled(val) => {
                self.microtasks.push_back(MicrotaskJob {
                    target: reaction.target,
                    is_rejection: false,
                    argument: val.clone(),
                    handler: reaction.on_fulfilled,
                });
            }
            PromiseState::Rejected(reason) => {
                self.microtasks.push_back(MicrotaskJob {
                    target: reaction.target,
                    is_rejection: true,
                    argument: reason.clone(),
                    handler: reaction.on_rejected,
                });
            }
        }
    }

    /// Executes all queued microtasks in FIFO order until the queue is empty.
    /// Returns the number of microtasks executed.
    pub fn drain_microtasks(&mut self) -> usize {
        let mut executed = 0usize;
        while let Some(job) = self.microtasks.pop_front() {
            executed += 1;
            match job.handler {
                ReactionHandler::Identity => {
                    self.fulfill_promise(job.target, job.argument);
                }
                ReactionHandler::Thrower => {
                    self.reject_promise(job.target, job.argument);
                }
                ReactionHandler::Callback(cb) => match cb(job.argument) {
                    PromiseTryOutcome::Value(val) => {
                        self.fulfill_promise(job.target, val);
                    }
                    PromiseTryOutcome::AdoptPromise(inner) => {
                        self.adopt_promise(job.target, inner);
                    }
                    PromiseTryOutcome::Throw(err) => {
                        self.reject_promise(job.target, err);
                    }
                },
            }
            let _ = job.is_rejection;
        }
        executed
    }

    /// Returns the current state of `id`, if registered.
    pub fn state(&self, id: PromiseId) -> Option<&PromiseState> {
        self.promises.get(&id).map(|r| &r.state)
    }

    /// Returns all currently rejected promises that have no attached handler.
    pub fn unhandled_rejections(&self) -> Vec<PromiseId> {
        let mut out: Vec<PromiseId> = self
            .promises
            .iter()
            .filter_map(|(&id, rec)| {
                if !rec.is_handled && matches!(rec.state, PromiseState::Rejected(_)) {
                    Some(id)
                } else {
                    None
                }
            })
            .collect();
        out.sort();
        out
    }

    /// Returns the number of pending microtasks in the FIFO queue.
    pub fn pending_microtasks(&self) -> usize {
        self.microtasks.len()
    }
}

impl Default for PromiseTryCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

/// Detailed classification produced by `ErrorIsErrorClassifier`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorClassification {
    pub is_error: bool,
    pub brand: Option<ErrorBrandKind>,
    pub realm: Option<RealmId>,
    pub is_cross_realm: bool,
    pub rejected_reason: Option<&'static str>,
}

/// ES2025 `Error.isError(arg)` cross-realm `[[ErrorData]]` brand classifier.
///
/// Distinguishes genuine Error instances (including `DOMException` and
/// cross-realm subclasses with an `[[ErrorData]]` internal slot) from spoofed
/// objects (`Object.create(Error.prototype)`), `Proxy` wrappers around errors,
/// and primitives.
pub struct ErrorIsErrorClassifier;

impl ErrorIsErrorClassifier {
    /// Implements ES2025 §20.5.2.1 `Error.isError(arg)`.
    pub fn is_error(arg: &ConformanceValue) -> bool {
        matches!(arg, ConformanceValue::Error { .. })
    }

    /// Classifies `arg` relative to `current_realm`, returning full diagnostic
    /// details including cross-realm status and why a non-Error was rejected.
    pub fn classify(arg: &ConformanceValue, current_realm: RealmId) -> ErrorClassification {
        match arg {
            ConformanceValue::Error { realm, kind, .. } => ErrorClassification {
                is_error: true,
                brand: Some(*kind),
                realm: Some(*realm),
                is_cross_realm: *realm != current_realm,
                rejected_reason: None,
            },
            ConformanceValue::Object {
                realm,
                is_proxy,
                prototype_name,
                ..
            } => {
                let reason = if *is_proxy {
                    "Proxy objects do not carry an [[ErrorData]] internal slot"
                } else if prototype_name
                    .as_deref()
                    .map(|p| p.contains("Error"))
                    .unwrap_or(false)
                {
                    "Object inherits from Error.prototype but lacks [[ErrorData]] internal slot"
                } else {
                    "Plain object lacks [[ErrorData]] internal slot"
                };
                ErrorClassification {
                    is_error: false,
                    brand: None,
                    realm: Some(*realm),
                    is_cross_realm: *realm != current_realm,
                    rejected_reason: Some(reason),
                }
            }
            _ => ErrorClassification {
                is_error: false,
                brand: None,
                realm: None,
                is_cross_realm: false,
                rejected_reason: Some("Primitive or non-Error value"),
            },
        }
    }

    /// Returns `true` if `arg` is a genuine `DOMException` carrying `[[ErrorData]]`.
    pub fn is_dom_exception(arg: &ConformanceValue) -> bool {
        matches!(
            arg,
            ConformanceValue::Error {
                kind: ErrorBrandKind::DomException,
                ..
            }
        )
    }

    /// Creates a genuine branded `ConformanceValue::Error` in `realm`.
    pub fn create_error(
        id: u64,
        realm: RealmId,
        kind: ErrorBrandKind,
        message: impl Into<String>,
        cause: Option<ConformanceValue>,
    ) -> ConformanceValue {
        ConformanceValue::Error {
            id,
            realm,
            kind,
            name: kind.canonical_name().to_string(),
            message: message.into(),
            cause: cause.map(Box::new),
        }
    }
}

/// Error returned by `Object.groupBy` / `Map.groupBy`.
#[derive(Debug, Clone, PartialEq)]
pub enum GroupByError {
    CallbackThrew {
        index: usize,
        reason: ConformanceValue,
    },
    IndexLimitExceeded {
        index: usize,
    },
}

impl fmt::Display for GroupByError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CallbackThrew { index, reason } => {
                write!(
                    f,
                    "groupBy callback threw at index {index}: {}",
                    reason.to_property_key()
                )
            }
            Self::IndexLimitExceeded { index } => {
                write!(f, "TypeError: groupBy index {index} exceeds 2^53 - 1")
            }
        }
    }
}

impl std::error::Error for GroupByError {}

/// Result of ES2024 `Object.groupBy(items, callbackfn)` — represents a
/// null-prototype object (`[[Prototype]] = null`) with insertion-ordered keys.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectGroupByResult {
    entries: Vec<(String, Vec<ConformanceValue>)>,
}

impl ObjectGroupByResult {
    /// Returns the grouped values for `key`, if present.
    pub fn get(&self, key: &str) -> Option<&[ConformanceValue]> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_slice())
    }

    /// Returns all group keys in insertion order.
    pub fn keys(&self) -> Vec<&str> {
        self.entries.iter().map(|(k, _)| k.as_str()).collect()
    }

    /// Returns the number of distinct groups.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if there are no groups.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Materializes this result as a null-prototype `ConformanceValue::Object`.
    pub fn to_conformance_object(&self, object_id: u64, realm: RealmId) -> ConformanceValue {
        let mut properties = BTreeMap::new();
        for (k, v) in &self.entries {
            properties.insert(k.clone(), ConformanceValue::Array(v.clone()));
        }
        ConformanceValue::Object {
            id: object_id,
            realm,
            prototype_name: None,
            properties,
            is_proxy: false,
        }
    }
}

/// Result of ES2024 `Map.groupBy(items, callbackfn)` — preserves arbitrary
/// ECMAScript keys under `SameValueZero` with `-0.0` canonicalized to `+0.0`.
#[derive(Debug, Clone, PartialEq)]
pub struct MapGroupByResult {
    entries: Vec<(ConformanceValue, Vec<ConformanceValue>)>,
}

impl MapGroupByResult {
    /// Looks up a group by `SameValueZero` key equality.
    pub fn get(&self, key: &ConformanceValue) -> Option<&[ConformanceValue]> {
        self.entries
            .iter()
            .find(|(k, _)| k.same_value_zero(key))
            .map(|(_, v)| v.as_slice())
    }

    /// Returns all `(key, group)` entries in insertion order.
    pub fn entries(&self) -> &[(ConformanceValue, Vec<ConformanceValue>)] {
        &self.entries
    }

    /// Returns the number of distinct keys.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if there are no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// ES2024 `Object.groupBy` and `Map.groupBy` implementation (`GroupBy` abstract operation).
pub struct ObjectGroupByEngine;

impl ObjectGroupByEngine {
    /// Canonicalizes `-0.0` to `+0.0` per ES2024 `CanonicalizeKeyedCollectionKey`.
    pub fn canonicalize_map_key(key: ConformanceValue) -> ConformanceValue {
        match key {
            ConformanceValue::Number(n) if n == 0.0 => ConformanceValue::Number(0.0),
            other => other,
        }
    }

    /// ES2024 §20.1.2.13 `Object.groupBy(items, callbackfn)`.
    pub fn object_group_by<F>(
        items: &[ConformanceValue],
        mut callback: F,
    ) -> Result<ObjectGroupByResult, GroupByError>
    where
        F: FnMut(&ConformanceValue, usize) -> Result<ConformanceValue, ConformanceValue>,
    {
        let mut entries: Vec<(String, Vec<ConformanceValue>)> = Vec::new();
        let mut index_map: HashMap<String, usize> = HashMap::new();

        for (index, item) in items.iter().enumerate() {
            let raw_key = callback(item, index)
                .map_err(|reason| GroupByError::CallbackThrew { index, reason })?;
            let key = raw_key.to_property_key();
            if let Some(&slot) = index_map.get(&key) {
                entries[slot].1.push(item.clone());
            } else {
                let slot = entries.len();
                index_map.insert(key.clone(), slot);
                entries.push((key, vec![item.clone()]));
            }
        }

        Ok(ObjectGroupByResult { entries })
    }

    /// ES2024 §24.1.2.1 `Map.groupBy(items, callbackfn)`.
    pub fn map_group_by<F>(
        items: &[ConformanceValue],
        mut callback: F,
    ) -> Result<MapGroupByResult, GroupByError>
    where
        F: FnMut(&ConformanceValue, usize) -> Result<ConformanceValue, ConformanceValue>,
    {
        let mut entries: Vec<(ConformanceValue, Vec<ConformanceValue>)> = Vec::new();

        for (index, item) in items.iter().enumerate() {
            let raw_key = callback(item, index)
                .map_err(|reason| GroupByError::CallbackThrew { index, reason })?;
            let key = Self::canonicalize_map_key(raw_key);
            if let Some((_, bucket)) = entries.iter_mut().find(|(k, _)| k.same_value_zero(&key)) {
                bucket.push(item.clone());
            } else {
                entries.push((key, vec![item.clone()]));
            }
        }

        Ok(MapGroupByResult { entries })
    }
}

/// One step yielded by an async iterator driving `Array.fromAsync`.
#[derive(Debug, Clone, PartialEq)]
pub enum AsyncIteratorStep {
    Value(ConformanceValue),
    Done,
    Reject(ConformanceValue),
}

/// Outcome of `Array.fromAsync` collection.
#[derive(Debug, Clone, PartialEq)]
pub struct ArrayFromAsyncResult {
    pub elements: Vec<ConformanceValue>,
    pub iterator_closed: bool,
    pub steps_awaited: usize,
}

/// Error returned when `Array.fromAsync` rejects.
#[derive(Debug, Clone, PartialEq)]
pub struct ArrayFromAsyncError {
    pub index: usize,
    pub reason: ConformanceValue,
    pub iterator_closed: bool,
}

/// ES2024 §23.1.2.2 `Array.fromAsync(asyncItems [, mapfn [, thisArg]])` collector.
///
/// Collects values in strict sequential order from an async iterable, a sync
/// iterable of promises/values, or an array-like object, applying an optional
/// mapping function and performing `AsyncIteratorClose` if mapping fails.
pub struct ArrayFromAsyncCollector;

impl ArrayFromAsyncCollector {
    /// Collects from an async iterator step sequence, optionally applying `mapfn`.
    pub fn collect_async<F>(
        steps: &[AsyncIteratorStep],
        mut mapfn: Option<F>,
    ) -> Result<ArrayFromAsyncResult, ArrayFromAsyncError>
    where
        F: FnMut(ConformanceValue, usize) -> Result<ConformanceValue, ConformanceValue>,
    {
        let mut elements = Vec::new();
        let mut steps_awaited = 0usize;

        for step in steps {
            steps_awaited += 1;
            match step {
                AsyncIteratorStep::Done => {
                    return Ok(ArrayFromAsyncResult {
                        elements,
                        iterator_closed: false,
                        steps_awaited,
                    });
                }
                AsyncIteratorStep::Reject(reason) => {
                    return Err(ArrayFromAsyncError {
                        index: elements.len(),
                        reason: reason.clone(),
                        iterator_closed: false,
                    });
                }
                AsyncIteratorStep::Value(val) => {
                    let index = elements.len();
                    let mapped = if let Some(ref mut f) = mapfn {
                        match f(val.clone(), index) {
                            Ok(v) => v,
                            Err(reason) => {
                                // Per ES2024 Array.fromAsync step 3.j.vi.3:
                                // if mapfn throws/rejects, call AsyncIteratorClose.
                                return Err(ArrayFromAsyncError {
                                    index,
                                    reason,
                                    iterator_closed: true,
                                });
                            }
                        }
                    } else {
                        val.clone()
                    };
                    elements.push(mapped);
                }
            }
        }

        Ok(ArrayFromAsyncResult {
            elements,
            iterator_closed: false,
            steps_awaited,
        })
    }

    /// Collects from a synchronous list of `PromiseId`s registered in a
    /// `PromiseTryCoordinator`, awaiting each promise in index order.
    pub fn collect_from_promises<F>(
        coordinator: &mut PromiseTryCoordinator,
        promise_ids: &[PromiseId],
        mut mapfn: Option<F>,
    ) -> Result<ArrayFromAsyncResult, ArrayFromAsyncError>
    where
        F: FnMut(ConformanceValue, usize) -> Result<ConformanceValue, ConformanceValue>,
    {
        coordinator.drain_microtasks();
        let mut elements = Vec::with_capacity(promise_ids.len());

        for (index, &pid) in promise_ids.iter().enumerate() {
            match coordinator.state(pid) {
                Some(PromiseState::Fulfilled(val)) => {
                    let v = val.clone();
                    let mapped = if let Some(ref mut f) = mapfn {
                        match f(v, index) {
                            Ok(m) => m,
                            Err(reason) => {
                                return Err(ArrayFromAsyncError {
                                    index,
                                    reason,
                                    iterator_closed: true,
                                });
                            }
                        }
                    } else {
                        v
                    };
                    elements.push(mapped);
                }
                Some(PromiseState::Rejected(reason)) => {
                    return Err(ArrayFromAsyncError {
                        index,
                        reason: reason.clone(),
                        iterator_closed: true,
                    });
                }
                Some(PromiseState::Pending) | None => {
                    return Err(ArrayFromAsyncError {
                        index,
                        reason: ConformanceValue::String(format!(
                            "Promise {} did not settle",
                            pid.0
                        )),
                        iterator_closed: true,
                    });
                }
            }
        }

        Ok(ArrayFromAsyncResult {
            elements,
            iterator_closed: false,
            steps_awaited: promise_ids.len(),
        })
    }
}

// ============================================================================
// E-17: Unicode Identifier & Strict-Mode Early Error Validator
// ============================================================================

/// Representative sorted inclusive Unicode `ID_Start` code point ranges
/// (Unicode 15.1 / ES2025 §12.7). Used both by `EsIdentifierValidator` and
/// by `E-15` `\p{ID_Start}` / `\p{ID_Continue}` Unicode property evaluation.
pub const ID_START_RANGES: &[(u32, u32)] = &[
    (0x0041, 0x005A), // A-Z
    (0x0061, 0x007A), // a-z
    (0x00AA, 0x00AA), // ª
    (0x00B5, 0x00B5), // µ
    (0x00BA, 0x00BA), // º
    (0x00C0, 0x00D6), // À-Ö
    (0x00D8, 0x00F6), // Ø-ö
    (0x00F8, 0x02C1), // ø-ˁ (Latin Extended-A/B, IPA)
    (0x02C6, 0x02D1), // Modifier letters
    (0x02E0, 0x02E4),
    (0x0370, 0x0374), // Greek and Coptic
    (0x0376, 0x0377),
    (0x037A, 0x037D),
    (0x037F, 0x037F),
    (0x0386, 0x0386),
    (0x0388, 0x038A),
    (0x038C, 0x038C),
    (0x038E, 0x03A1),
    (0x03A3, 0x03F5),
    (0x03F7, 0x0481), // Cyrillic
    (0x048A, 0x052F),
    (0x0531, 0x0556), // Armenian
    (0x0560, 0x0588),
    (0x05D0, 0x05EA), // Hebrew
    (0x0620, 0x064A), // Arabic
    (0x066E, 0x066F),
    (0x0671, 0x06D3),
    (0x0904, 0x0939), // Devanagari
    (0x0958, 0x0961),
    (0x0971, 0x0980),
    (0x1E00, 0x1EFF), // Latin Extended Additional
    (0x2102, 0x2102), // Double-struck C
    (0x2107, 0x2107),
    (0x210A, 0x2113),
    (0x2115, 0x2115),
    (0x2118, 0x211D),
    (0x2124, 0x2124),
    (0x2126, 0x2126),
    (0x2128, 0x2128),
    (0x212A, 0x2139),
    (0x3005, 0x3007), // CJK symbols & ideographic zero
    (0x3041, 0x3096), // Hiragana
    (0x30A1, 0x30FA), // Katakana
    (0x3105, 0x312F), // Bopomofo
    (0x3400, 0x4DBF), // CJK Unified Ideographs Extension A
    (0x4E00, 0x9FFF), // CJK Unified Ideographs
    (0xAC00, 0xD7A3), // Hangul Syllables
    (0xF900, 0xFA6D), // CJK Compatibility Ideographs
    (0xFF21, 0xFF3A), // Fullwidth A-Z
    (0xFF41, 0xFF5A), // Fullwidth a-z
    (0x1D400, 0x1D454), // Mathematical Alphanumeric Symbols
    (0x1D456, 0x1D49C),
    (0x20000, 0x2A6DF), // CJK Extension B
];

/// Additional code point ranges belonging to Unicode `ID_Continue` beyond
/// `ID_Start` (ASCII digits, underscore, combining marks, connector punctuation).
pub const ID_CONTINUE_EXTRA_RANGES: &[(u32, u32)] = &[
    (0x0030, 0x0039), // 0-9
    (0x005F, 0x005F), // _
    (0x00B7, 0x00B7), // Middle dot
    (0x0300, 0x036F), // Combining Diacritical Marks
    (0x0660, 0x0669), // Arabic-Indic digits
    (0x0900, 0x0903), // Devanagari combining signs
    (0x093A, 0x094F), // Devanagari vowel signs
    (0x0966, 0x096F), // Devanagari digits
    (0x1369, 0x1371), // Ethiopic digits
    (0x19DA, 0x19DA),
    (0x203F, 0x2040), // Undertie, character tie
    (0x3099, 0x309A), // Katakana-Hiragana voiced sound marks
    (0xFE33, 0xFE34), // Presentation form vertical low lines
    (0xFE4D, 0xFE4F), // Dashed/centreline/wavy low lines
    (0xFF10, 0xFF19), // Fullwidth digits
    (0xFF3F, 0xFF3F), // Fullwidth low line
];

fn in_sorted_ranges(cp: u32, ranges: &[(u32, u32)]) -> bool {
    ranges
        .binary_search_by(|&(lo, hi)| {
            if cp < lo {
                std::cmp::Ordering::Greater
            } else if cp > hi {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Errors produced while validating or decoding ECMAScript identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentifierError {
    EmptyIdentifier,
    InvalidStartChar { ch: char },
    InvalidContinueChar { ch: char, offset: usize },
    InvalidUnicodeEscape { offset: usize },
    OutOfRangeCodePoint { value: u32, offset: usize },
    ReservedWord { name: String },
    StrictModeReservedWord { name: String },
    RestrictedStrictBinding { name: String },
    ContextualKeywordForbidden { name: String, context: &'static str },
    InvalidPrivateIdentifier { raw: String },
}

impl fmt::Display for IdentifierError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyIdentifier => write!(f, "SyntaxError: empty identifier"),
            Self::InvalidStartChar { ch } => {
                write!(f, "SyntaxError: invalid identifier start character '{ch}'")
            }
            Self::InvalidContinueChar { ch, offset } => {
                write!(
                    f,
                    "SyntaxError: invalid identifier continue character '{ch}' at byte {offset}"
                )
            }
            Self::InvalidUnicodeEscape { offset } => {
                write!(
                    f,
                    "SyntaxError: malformed Unicode escape in identifier at byte {offset}"
                )
            }
            Self::OutOfRangeCodePoint { value, offset } => {
                write!(
                    f,
                    "SyntaxError: Unicode escape 0x{value:X} out of range at byte {offset}"
                )
            }
            Self::ReservedWord { name } => {
                write!(f, "SyntaxError: unexpected reserved word '{name}'")
            }
            Self::StrictModeReservedWord { name } => {
                write!(
                    f,
                    "SyntaxError: unexpected strict mode reserved word '{name}'"
                )
            }
            Self::RestrictedStrictBinding { name } => {
                write!(
                    f,
                    "SyntaxError: cannot bind or assign to '{name}' in strict mode"
                )
            }
            Self::ContextualKeywordForbidden { name, context } => {
                write!(
                    f,
                    "SyntaxError: '{name}' is not allowed as an identifier in {context}"
                )
            }
            Self::InvalidPrivateIdentifier { raw } => {
                write!(f, "SyntaxError: invalid private identifier '{raw}'")
            }
        }
    }
}

impl std::error::Error for IdentifierError {}

/// ES2025 §12.7 Unicode Identifier & Keyword Validator.
pub struct EsIdentifierValidator;

impl EsIdentifierValidator {
    /// Returns `true` if `c` is a valid ECMAScript `IdentifierStartChar`
    /// (`$`, `_`, or Unicode `ID_Start`).
    #[inline]
    pub fn is_identifier_start(c: char) -> bool {
        c == '$' || c == '_' || in_sorted_ranges(c as u32, ID_START_RANGES)
    }

    /// Returns `true` if `c` is a valid ECMAScript `IdentifierPartChar`
    /// (`$`, `_`, ZWNJ `\u{200C}`, ZWJ `\u{200D}`, `ID_Start`, or `ID_Continue`).
    #[inline]
    pub fn is_identifier_part(c: char) -> bool {
        let cp = c as u32;
        c == '$'
            || c == '_'
            || cp == 0x200C
            || cp == 0x200D
            || in_sorted_ranges(cp, ID_START_RANGES)
            || in_sorted_ranges(cp, ID_CONTINUE_EXTRA_RANGES)
    }

    /// Decodes `\uXXXX` and `\u{XXXXXX}` Unicode escape sequences inside an
    /// identifier token and returns `(decoded_name, had_escape)`.
    pub fn decode_identifier_escapes(raw: &str) -> Result<(String, bool), IdentifierError> {
        if raw.is_empty() {
            return Err(IdentifierError::EmptyIdentifier);
        }
        let bytes = raw.as_bytes();
        let mut out = String::with_capacity(raw.len());
        let mut had_escape = false;
        let mut i = 0usize;

        while i < bytes.len() {
            if bytes[i] == b'\\' {
                if i + 1 >= bytes.len() || bytes[i + 1] != b'u' {
                    return Err(IdentifierError::InvalidUnicodeEscape { offset: i });
                }
                had_escape = true;
                let esc_start = i;
                i += 2;
                if i < bytes.len() && bytes[i] == b'{' {
                    i += 1;
                    let hex_start = i;
                    let mut val: u32 = 0;
                    while i < bytes.len() && bytes[i] != b'}' {
                        let d = hex_nibble(bytes[i]).ok_or(
                            IdentifierError::InvalidUnicodeEscape { offset: esc_start },
                        )?;
                        val = val.saturating_mul(16).saturating_add(d);
                        if val > 0x10_FFFF {
                            return Err(IdentifierError::OutOfRangeCodePoint {
                                value: val,
                                offset: esc_start,
                            });
                        }
                        i += 1;
                    }
                    if i == hex_start || i >= bytes.len() || bytes[i] != b'}' {
                        return Err(IdentifierError::InvalidUnicodeEscape { offset: esc_start });
                    }
                    i += 1; // consume '}'
                    let ch = char::from_u32(val).ok_or(IdentifierError::OutOfRangeCodePoint {
                        value: val,
                        offset: esc_start,
                    })?;
                    out.push(ch);
                } else {
                    if i + 4 > bytes.len() {
                        return Err(IdentifierError::InvalidUnicodeEscape { offset: esc_start });
                    }
                    let mut val: u32 = 0;
                    for b in &bytes[i..i + 4] {
                        let d = hex_nibble(*b).ok_or(IdentifierError::InvalidUnicodeEscape {
                            offset: esc_start,
                        })?;
                        val = (val << 4) | d;
                    }
                    i += 4;
                    let ch = char::from_u32(val).ok_or(IdentifierError::OutOfRangeCodePoint {
                        value: val,
                        offset: esc_start,
                    })?;
                    out.push(ch);
                }
            } else {
                let ch = raw[i..].chars().next().unwrap_or('\0');
                out.push(ch);
                i += ch.len_utf8();
            }
        }

        // Validate identifier start and continue characters on the decoded form.
        let mut chars = out.char_indices();
        let Some((_, first)) = chars.next() else {
            return Err(IdentifierError::EmptyIdentifier);
        };
        if !Self::is_identifier_start(first) {
            return Err(IdentifierError::InvalidStartChar { ch: first });
        }
        for (offset, ch) in chars {
            if !Self::is_identifier_part(ch) {
                return Err(IdentifierError::InvalidContinueChar { ch, offset });
            }
        }

        Ok((out, had_escape))
    }

    /// Returns `true` if `raw` is a syntactically valid ECMAScript `IdentifierName`
    /// (including Unicode escapes).
    pub fn is_valid_identifier_name(raw: &str) -> bool {
        Self::decode_identifier_escapes(raw).is_ok()
    }

    /// Returns `true` if `name` is an unconditional ECMAScript reserved word
    /// (ES2025 §12.7.2).
    pub fn is_reserved_word(name: &str) -> bool {
        matches!(
            name,
            "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "debugger"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "function"
                | "if"
                | "import"
                | "in"
                | "instanceof"
                | "new"
                | "null"
                | "return"
                | "super"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "typeof"
                | "var"
                | "void"
                | "while"
                | "with"
        )
    }

    /// Returns `true` if `name` is a strict-mode-only future reserved word
    /// (ES2025 §12.7.2.1).
    pub fn is_strict_mode_reserved_word(name: &str) -> bool {
        matches!(
            name,
            "implements"
                | "interface"
                | "let"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "static"
                | "yield"
        )
    }

    /// Returns `true` if `name` is `"eval"` or `"arguments"`.
    pub fn is_restricted_strict_binding(name: &str) -> bool {
        matches!(name, "eval" | "arguments")
    }

    /// Validates a `BindingIdentifier` in the given syntactic context, returning
    /// the decoded identifier string on success.
    pub fn validate_binding_identifier(
        raw: &str,
        strict: bool,
        in_module: bool,
        in_async: bool,
        in_generator: bool,
    ) -> Result<String, IdentifierError> {
        let (decoded, _had_escape) = Self::decode_identifier_escapes(raw)?;

        // `await` is reserved in modules and async functions, but allowed in
        // non-async scripts.
        if decoded == "await" {
            if in_module || in_async {
                return Err(IdentifierError::ContextualKeywordForbidden {
                    name: decoded,
                    context: if in_module {
                        "module code"
                    } else {
                        "async function"
                    },
                });
            }
            return Ok(decoded);
        }

        if Self::is_reserved_word(&decoded) {
            return Err(IdentifierError::ReservedWord { name: decoded });
        }

        if decoded == "yield" && (strict || in_generator) {
            return Err(IdentifierError::ContextualKeywordForbidden {
                name: decoded,
                context: if in_generator {
                    "generator function"
                } else {
                    "strict mode"
                },
            });
        }

        if strict && Self::is_strict_mode_reserved_word(&decoded) {
            return Err(IdentifierError::StrictModeReservedWord { name: decoded });
        }

        if strict && Self::is_restricted_strict_binding(&decoded) {
            return Err(IdentifierError::RestrictedStrictBinding { name: decoded });
        }

        Ok(decoded)
    }

    /// Validates a private identifier (`#Name`) per ES2025 §12.7.1.
    /// Rejects `#constructor` for class element declarations when `forbid_constructor` is true.
    pub fn validate_private_identifier(
        raw: &str,
        forbid_constructor: bool,
    ) -> Result<String, IdentifierError> {
        let Some(rest) = raw.strip_prefix('#') else {
            return Err(IdentifierError::InvalidPrivateIdentifier {
                raw: raw.to_string(),
            });
        };
        let (decoded, _) = Self::decode_identifier_escapes(rest).map_err(|_| {
            IdentifierError::InvalidPrivateIdentifier {
                raw: raw.to_string(),
            }
        })?;
        if forbid_constructor && decoded == "constructor" {
            return Err(IdentifierError::InvalidPrivateIdentifier {
                raw: raw.to_string(),
            });
        }
        Ok(format!("#{decoded}"))
    }
}

#[inline]
fn hex_nibble(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some((b - b'0') as u32),
        b'a'..=b'f' => Some((b - b'a' + 10) as u32),
        b'A'..=b'F' => Some((b - b'A' + 10) as u32),
        _ => None,
    }
}

/// Kind of ECMAScript early error detected by `StrictModeAudit` or `EarlyErrorChecker`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EarlyErrorKind {
    DuplicateParameter {
        name: String,
    },
    UseStrictWithNonSimpleParameters,
    WithStatementInStrictMode,
    RestrictedStrictBinding {
        name: String,
    },
    RestrictedStrictAssignment {
        name: String,
    },
    DeleteUnqualifiedIdentifierInStrictMode {
        name: String,
    },
    LegacyOctalInStrictMode {
        literal: String,
    },
    StrictModeReservedWord {
        name: String,
    },
    DuplicateLexicalBinding {
        name: String,
    },
    LexicalVarCollision {
        name: String,
    },
    ConstWithoutInitializer {
        name: String,
    },
    LetInLexicalBinding,
    AwaitOutsideAsyncContext,
    AwaitInAsyncDefaultParameter,
    YieldOutsideGeneratorContext,
    YieldInGeneratorDefaultParameter,
    SuperCallOutsideDerivedConstructor,
    SuperPropertyOutsideMethod,
    NewTargetOutsideFunction,
    UndeclaredPrivateName {
        name: String,
    },
    DuplicatePrivateName {
        name: String,
    },
    PrivateConstructorForbidden,
    DeletePrivateFieldForbidden {
        name: String,
    },
    IllegalBreakTarget {
        label: Option<String>,
    },
    IllegalContinueTarget {
        label: Option<String>,
    },
    ReturnOutsideFunction,
    DuplicateSwitchDefault,
    DuplicateProtoProperty,
    ModuleDeclarationInScript {
        kind: &'static str,
    },
    DuplicateExportName {
        name: String,
    },
    InvalidIdentifier {
        detail: String,
    },
}

/// A single ECMAScript Early Error report with context label and spec section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EarlyError {
    pub kind: EarlyErrorKind,
    pub spec_section: &'static str,
    pub context: String,
}

impl fmt::Display for EarlyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SyntaxError [ES {}] in {}: {:?}",
            self.spec_section, self.context, self.kind
        )
    }
}

/// Directive prologue inspection and strict-mode activation auditor.
pub struct StrictModeAudit;

impl StrictModeAudit {
    /// Checks whether a sequence of raw directive prologue string literals
    /// activates strict mode (`"use strict"` or `'use strict'` with NO escape
    /// sequences or line continuations, per ES2025 §11.2.1).
    pub fn has_use_strict_directive(raw_directives: &[&str]) -> bool {
        raw_directives
            .iter()
            .any(|&d| d == "\"use strict\"" || d == "'use strict'")
    }

    /// Audits a function header and body summary for strict-mode early errors.
    pub fn audit_function(unit: &FunctionCheckUnit) -> Vec<EarlyError> {
        let mut errors = Vec::new();
        let effective_strict = unit.enclosing_strict || unit.has_use_strict_directive;

        // ES2016+ §15.2.1: "use strict" directive is a SyntaxError if the
        // parameter list is non-simple (contains default, rest, or destructuring).
        if unit.has_use_strict_directive && !unit.is_simple_parameter_list {
            errors.push(EarlyError {
                kind: EarlyErrorKind::UseStrictWithNonSimpleParameters,
                spec_section: "15.2.1",
                context: unit.name.clone(),
            });
        }

        // Duplicate parameter names are forbidden in strict mode, arrow functions,
        // methods, constructors, or whenever the parameter list is non-simple.
        let forbid_dup_params =
            effective_strict || !unit.is_simple_parameter_list || unit.forbid_duplicate_params;
        let mut seen_params: HashSet<String> = HashSet::new();

        for raw_param in &unit.parameters {
            match EsIdentifierValidator::validate_binding_identifier(
                raw_param,
                effective_strict,
                unit.in_module,
                unit.is_async,
                unit.is_generator,
            ) {
                Ok(decoded) => {
                    if forbid_dup_params && !seen_params.insert(decoded.clone()) {
                        errors.push(EarlyError {
                            kind: EarlyErrorKind::DuplicateParameter { name: decoded },
                            spec_section: "15.1.1",
                            context: unit.name.clone(),
                        });
                    }
                }
                Err(IdentifierError::RestrictedStrictBinding { name }) => {
                    errors.push(EarlyError {
                        kind: EarlyErrorKind::RestrictedStrictBinding { name },
                        spec_section: "13.1.1",
                        context: unit.name.clone(),
                    });
                }
                Err(IdentifierError::StrictModeReservedWord { name }) => {
                    errors.push(EarlyError {
                        kind: EarlyErrorKind::StrictModeReservedWord { name },
                        spec_section: "12.7.2.1",
                        context: unit.name.clone(),
                    });
                }
                Err(other) => {
                    errors.push(EarlyError {
                        kind: EarlyErrorKind::InvalidIdentifier {
                            detail: other.to_string(),
                        },
                        spec_section: "12.7",
                        context: unit.name.clone(),
                    });
                }
            }
        }

        // Strict-mode body restrictions.
        if effective_strict {
            if unit.contains_with_statement {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::WithStatementInStrictMode,
                    spec_section: "14.11.1",
                    context: unit.name.clone(),
                });
            }
            for target in &unit.assignment_targets {
                if EsIdentifierValidator::is_restricted_strict_binding(target) {
                    errors.push(EarlyError {
                        kind: EarlyErrorKind::RestrictedStrictAssignment {
                            name: target.clone(),
                        },
                        spec_section: "13.15.1",
                        context: unit.name.clone(),
                    });
                }
            }
            for deleted in &unit.deleted_identifiers {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::DeleteUnqualifiedIdentifierInStrictMode {
                        name: deleted.clone(),
                    },
                    spec_section: "13.5.1.1",
                    context: unit.name.clone(),
                });
            }
            for octal in &unit.legacy_octal_literals {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::LegacyOctalInStrictMode {
                        literal: octal.clone(),
                    },
                    spec_section: "12.9.3.1",
                    context: unit.name.clone(),
                });
            }
        }

        // `await` and `yield` contextual early errors.
        if unit.uses_await_in_default_param && unit.is_async {
            errors.push(EarlyError {
                kind: EarlyErrorKind::AwaitInAsyncDefaultParameter,
                spec_section: "15.8.1",
                context: unit.name.clone(),
            });
        }
        if unit.uses_await_expr && !unit.is_async {
            errors.push(EarlyError {
                kind: EarlyErrorKind::AwaitOutsideAsyncContext,
                spec_section: "15.8.1",
                context: unit.name.clone(),
            });
        }
        if unit.uses_yield_in_default_param && unit.is_generator {
            errors.push(EarlyError {
                kind: EarlyErrorKind::YieldInGeneratorDefaultParameter,
                spec_section: "15.5.1",
                context: unit.name.clone(),
            });
        }
        if unit.uses_yield_expr && !unit.is_generator {
            errors.push(EarlyError {
                kind: EarlyErrorKind::YieldOutsideGeneratorContext,
                spec_section: "15.5.1",
                context: unit.name.clone(),
            });
        }

        // `super()` and `super.prop` checks.
        if unit.uses_super_call && !unit.is_derived_constructor {
            errors.push(EarlyError {
                kind: EarlyErrorKind::SuperCallOutsideDerivedConstructor,
                spec_section: "15.2.1",
                context: unit.name.clone(),
            });
        }
        if unit.uses_super_property && !unit.allow_super_property {
            errors.push(EarlyError {
                kind: EarlyErrorKind::SuperPropertyOutsideMethod,
                spec_section: "15.2.1",
                context: unit.name.clone(),
            });
        }

        errors
    }
}

/// Summary of a function/method/arrow/constructor for early-error checking.
#[derive(Debug, Clone, Default)]
pub struct FunctionCheckUnit {
    pub name: String,
    pub enclosing_strict: bool,
    pub in_module: bool,
    pub has_use_strict_directive: bool,
    pub is_simple_parameter_list: bool,
    pub forbid_duplicate_params: bool,
    pub is_async: bool,
    pub is_generator: bool,
    pub is_derived_constructor: bool,
    pub allow_super_property: bool,
    pub parameters: Vec<String>,
    pub contains_with_statement: bool,
    pub assignment_targets: Vec<String>,
    pub deleted_identifiers: Vec<String>,
    pub legacy_octal_literals: Vec<String>,
    pub uses_await_expr: bool,
    pub uses_await_in_default_param: bool,
    pub uses_yield_expr: bool,
    pub uses_yield_in_default_param: bool,
    pub uses_super_call: bool,
    pub uses_super_property: bool,
}

/// Kind of private class element (`#x`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivateElementKind {
    Field,
    Method,
    Getter,
    Setter,
}

/// Private class member declaration inside a `ClassCheckUnit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateElementDecl {
    pub raw_name: String,
    pub kind: PrivateElementKind,
    pub is_static: bool,
}

/// Class body summary for private-name scope and early-error validation.
#[derive(Debug, Clone, Default)]
pub struct ClassCheckUnit {
    pub name: String,
    pub has_extends: bool,
    pub private_declarations: Vec<PrivateElementDecl>,
    pub private_references: Vec<String>,
    pub deleted_private_fields: Vec<String>,
    pub nested_classes: Vec<ClassCheckUnit>,
}

/// Lexical/var scope summary for block, script, or module early-error validation.
#[derive(Debug, Clone, Default)]
pub struct ScopeCheckUnit {
    pub label: String,
    pub is_module: bool,
    pub is_strict: bool,
    pub in_function: bool,
    pub in_loop: bool,
    pub in_switch: bool,
    pub active_labels: Vec<String>,
    pub let_bindings: Vec<String>,
    pub const_bindings: Vec<(String, bool)>, // (name, has_initializer)
    pub var_bindings: Vec<String>,
    pub break_targets: Vec<Option<String>>,
    pub continue_targets: Vec<Option<String>>,
    pub has_return_statement: bool,
    pub has_new_target: bool,
    pub switch_default_count: usize,
    pub duplicate_proto_in_object_literal: bool,
    pub has_import_or_export: bool,
    pub exported_names: Vec<String>,
}

/// Comprehensive ES2025 Early Error Checker (`E-17`).
///
/// Validates function headers/bodies, class private identifier scopes,
/// lexical/var collisions, control-flow targets, and module/script boundaries.
pub struct EarlyErrorChecker;

impl EarlyErrorChecker {
    /// Runs `StrictModeAudit::audit_function` on `unit`.
    pub fn check_function(unit: &FunctionCheckUnit) -> Vec<EarlyError> {
        StrictModeAudit::audit_function(unit)
    }

    /// Validates a class and any nested classes for private identifier `#x`
    /// declarations, duplicates (allowing matching staticness getter+setter
    /// pairs), `#constructor` prohibition, `delete obj.#x` prohibition, and
    /// undeclared `#x` references against the enclosing private-name scope chain.
    pub fn check_class(
        unit: &ClassCheckUnit,
        outer_private_names: &HashSet<String>,
    ) -> Vec<EarlyError> {
        let mut errors = Vec::new();
        // Track `(kind_mask, is_static)` per declared private name:
        // bit 0 = getter, bit 1 = setter, bit 2 = field/method.
        let mut declared: HashMap<String, (u8, bool)> = HashMap::new();

        for decl in &unit.private_declarations {
            if decl.raw_name == "#constructor" {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::PrivateConstructorForbidden,
                    spec_section: "15.7.1",
                    context: unit.name.clone(),
                });
                continue;
            }
            let normalized = match EsIdentifierValidator::validate_private_identifier(
                &decl.raw_name,
                true,
            ) {
                Ok(n) => n,
                Err(e) => {
                    errors.push(EarlyError {
                        kind: EarlyErrorKind::InvalidIdentifier {
                            detail: e.to_string(),
                        },
                        spec_section: "12.7.1",
                        context: unit.name.clone(),
                    });
                    continue;
                }
            };

            let bit: u8 = match decl.kind {
                PrivateElementKind::Getter => 0b001,
                PrivateElementKind::Setter => 0b010,
                PrivateElementKind::Field | PrivateElementKind::Method => 0b100,
            };

            if let Some(&mut (ref mut mask, existing_static)) = declared.get_mut(&normalized) {
                // Only valid combination: getter + setter with identical staticness.
                let is_valid_accessor_pair = existing_static == decl.is_static
                    && (*mask == 0b001 && bit == 0b010 || *mask == 0b010 && bit == 0b001);
                if is_valid_accessor_pair {
                    *mask |= bit;
                } else {
                    errors.push(EarlyError {
                        kind: EarlyErrorKind::DuplicatePrivateName {
                            name: normalized.clone(),
                        },
                        spec_section: "15.7.1",
                        context: unit.name.clone(),
                    });
                }
            } else {
                declared.insert(normalized, (bit, decl.is_static));
            }
        }

        // Build visible private-name scope for this class body and nested classes.
        let mut visible = outer_private_names.clone();
        for name in declared.keys() {
            visible.insert(name.clone());
        }

        // `delete obj.#x` is always an Early Error (ES2025 §13.5.1.1).
        for del_name in &unit.deleted_private_fields {
            errors.push(EarlyError {
                kind: EarlyErrorKind::DeletePrivateFieldForbidden {
                    name: del_name.clone(),
                },
                spec_section: "13.5.1.1",
                context: unit.name.clone(),
            });
        }

        // Every `#x` referenced inside the class must exist in `visible`.
        for ref_name in &unit.private_references {
            if !visible.contains(ref_name) {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::UndeclaredPrivateName {
                        name: ref_name.clone(),
                    },
                    spec_section: "15.7.1",
                    context: unit.name.clone(),
                });
            }
        }

        for nested in &unit.nested_classes {
            errors.extend(Self::check_class(nested, &visible));
        }

        errors
    }

    /// Validates lexical/var bindings, `const` initializers, control-flow
    /// targets, `new.target`, `switch` defaults, duplicate `__proto__`, and
    /// module/script boundaries for a `ScopeCheckUnit`.
    pub fn check_scope(unit: &ScopeCheckUnit) -> Vec<EarlyError> {
        let mut errors = Vec::new();
        let strict = unit.is_strict || unit.is_module;
        let mut lexical_set: HashSet<String> = HashSet::new();

        for name in &unit.let_bindings {
            if name == "let" {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::LetInLexicalBinding,
                    spec_section: "14.3.1.1",
                    context: unit.label.clone(),
                });
            }
            if strict && EsIdentifierValidator::is_restricted_strict_binding(name) {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::RestrictedStrictBinding { name: name.clone() },
                    spec_section: "13.1.1",
                    context: unit.label.clone(),
                });
            }
            if !lexical_set.insert(name.clone()) {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::DuplicateLexicalBinding { name: name.clone() },
                    spec_section: "14.2.1",
                    context: unit.label.clone(),
                });
            }
        }

        for (name, has_init) in &unit.const_bindings {
            if name == "let" {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::LetInLexicalBinding,
                    spec_section: "14.3.1.1",
                    context: unit.label.clone(),
                });
            }
            if !has_init {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::ConstWithoutInitializer { name: name.clone() },
                    spec_section: "14.3.1.1",
                    context: unit.label.clone(),
                });
            }
            if strict && EsIdentifierValidator::is_restricted_strict_binding(name) {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::RestrictedStrictBinding { name: name.clone() },
                    spec_section: "13.1.1",
                    context: unit.label.clone(),
                });
            }
            if !lexical_set.insert(name.clone()) {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::DuplicateLexicalBinding { name: name.clone() },
                    spec_section: "14.2.1",
                    context: unit.label.clone(),
                });
            }
        }

        for name in &unit.var_bindings {
            if strict && EsIdentifierValidator::is_restricted_strict_binding(name) {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::RestrictedStrictBinding { name: name.clone() },
                    spec_section: "13.1.1",
                    context: unit.label.clone(),
                });
            }
            if lexical_set.contains(name) {
                errors.push(EarlyError {
                    kind: EarlyErrorKind::LexicalVarCollision { name: name.clone() },
                    spec_section: "14.2.1",
                    context: unit.label.clone(),
                });
            }
        }

        // Control-flow early errors.
        for target in &unit.break_targets {
            match target {
                None => {
                    if !unit.in_loop && !unit.in_switch {
                        errors.push(EarlyError {
                            kind: EarlyErrorKind::IllegalBreakTarget { label: None },
                            spec_section: "14.9.1",
                            context: unit.label.clone(),
                        });
                    }
                }
                Some(lbl) => {
                    if !unit.active_labels.contains(lbl) {
                        errors.push(EarlyError {
                            kind: EarlyErrorKind::IllegalBreakTarget {
                                label: Some(lbl.clone()),
                            },
                            spec_section: "14.9.1",
                            context: unit.label.clone(),
                        });
                    }
                }
            }
        }

        for target in &unit.continue_targets {
            match target {
                None => {
                    if !unit.in_loop {
                        errors.push(EarlyError {
                            kind: EarlyErrorKind::IllegalContinueTarget { label: None },
                            spec_section: "14.8.1",
                            context: unit.label.clone(),
                        });
                    }
                }
                Some(lbl) => {
                    if !unit.in_loop || !unit.active_labels.contains(lbl) {
                        errors.push(EarlyError {
                            kind: EarlyErrorKind::IllegalContinueTarget {
                                label: Some(lbl.clone()),
                            },
                            spec_section: "14.8.1",
                            context: unit.label.clone(),
                        });
                    }
                }
            }
        }

        if unit.has_return_statement && !unit.in_function {
            errors.push(EarlyError {
                kind: EarlyErrorKind::ReturnOutsideFunction,
                spec_section: "14.10.1",
                context: unit.label.clone(),
            });
        }

        if unit.has_new_target && !unit.in_function {
            errors.push(EarlyError {
                kind: EarlyErrorKind::NewTargetOutsideFunction,
                spec_section: "16.1.1",
                context: unit.label.clone(),
            });
        }

        if unit.switch_default_count > 1 {
            errors.push(EarlyError {
                kind: EarlyErrorKind::DuplicateSwitchDefault,
                spec_section: "14.12.1",
                context: unit.label.clone(),
            });
        }

        if unit.duplicate_proto_in_object_literal {
            errors.push(EarlyError {
                kind: EarlyErrorKind::DuplicateProtoProperty,
                spec_section: "13.2.5.1",
                context: unit.label.clone(),
            });
        }

        if unit.has_import_or_export && !unit.is_module {
            errors.push(EarlyError {
                kind: EarlyErrorKind::ModuleDeclarationInScript {
                    kind: "import/export",
                },
                spec_section: "16.1.1",
                context: unit.label.clone(),
            });
        }

        if unit.is_module {
            let mut seen_exports: HashSet<&str> = HashSet::new();
            for exp in &unit.exported_names {
                if !seen_exports.insert(exp.as_str()) {
                    errors.push(EarlyError {
                        kind: EarlyErrorKind::DuplicateExportName { name: exp.clone() },
                        spec_section: "16.2.1.1",
                        context: unit.label.clone(),
                    });
                }
            }
        }

        errors
    }
}

/// Summary of a single test262-style conformance category (`E-13..E-17`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConformanceCategorySummary {
    pub code: &'static str,
    pub title: &'static str,
    pub passed: usize,
    pub failed: usize,
    pub failures: Vec<String>,
}

/// Aggregate conformance report returned by `EsConformanceSuite::run_all()`.
#[derive(Debug, Clone, PartialEq)]
pub struct ConformanceSuiteReport {
    pub categories: Vec<ConformanceCategorySummary>,
    pub total_passed: usize,
    pub total_failed: usize,
}

impl ConformanceSuiteReport {
    /// Returns the pass rate in `[0.0, 100.0]`.
    pub fn pass_rate_percent(&self) -> f64 {
        let total = self.total_passed + self.total_failed;
        if total == 0 {
            100.0
        } else {
            (self.total_passed as f64 / total as f64) * 100.0
        }
    }

    /// Returns `true` if every conformance check passed with zero failures.
    pub fn all_passed(&self) -> bool {
        self.total_failed == 0
    }
}

/// Built-in test262-aligned ECMAScript conformance harness covering `E-13..E-17`.
pub struct EsConformanceSuite;

impl EsConformanceSuite {
    /// Runs the full `E-13..E-17` conformance verification suite and returns a
    /// structured summary report.
    pub fn run_all() -> ConformanceSuiteReport {
        let categories = vec![
            Self::run_e13_annex_b(),
            Self::run_e14_float16(),
            Self::run_e15_regexp_v(),
            Self::run_e16_es2025_builtins(),
            Self::run_e17_early_errors(),
        ];
        let total_passed = categories.iter().map(|c| c.passed).sum();
        let total_failed = categories.iter().map(|c| c.failed).sum();
        ConformanceSuiteReport {
            categories,
            total_passed,
            total_failed,
        }
    }

    fn check(summary: &mut ConformanceCategorySummary, name: &str, ok: bool) {
        if ok {
            summary.passed += 1;
        } else {
            summary.failed += 1;
            summary.failures.push(name.to_string());
        }
    }

    fn run_e13_annex_b() -> ConformanceCategorySummary {
        let mut s = ConformanceCategorySummary {
            code: "E-13",
            title: "Annex B Legacy Web Compatibility",
            passed: 0,
            failed: 0,
            failures: Vec::new(),
        };
        Self::check(
            &mut s,
            "String.prototype.anchor escaping",
            AnnexBStringHtmlMethods::anchor("hi", "a\"b") == "<a name=\"a&quot;b\">hi</a>",
        );
        Self::check(
            &mut s,
            "escape/unescape roundtrip",
            AnnexBStringHtmlMethods::unescape(&AnnexBStringHtmlMethods::escape("a b+c\u{0100}"))
                == "a b+c\u{0100}",
        );
        let t_1999 = AnnexBDateYear::set_year(0.0, 99.0);
        Self::check(
            &mut s,
            "Date.prototype.getYear/setYear",
            AnnexBDateYear::get_year(0.0) == 70.0 && AnnexBDateYear::get_year(t_1999) == 99.0,
        );
        let oct = OctalEscapeDecoder::decode_string_body("\\101", EscapeContext::SloppyString);
        Self::check(
            &mut s,
            "Legacy octal \\101 -> 'A'",
            oct.as_deref() == Ok("A"),
        );
        s
    }

    fn run_e14_float16() -> ConformanceCategorySummary {
        let mut s = ConformanceCategorySummary {
            code: "E-14",
            title: "IEEE 754 Binary16 Float16",
            passed: 0,
            failed: 0,
            failures: Vec::new(),
        };
        Self::check(&mut s, "1.0 -> 0x3C00", f64_to_f16_bits(1.0) == 0x3C00);
        Self::check(
            &mut s,
            "-0.0 -> 0x8000",
            f64_to_f16_bits(-0.0) == 0x8000 && f16_bits_to_f64(0x8000).is_sign_negative(),
        );
        Self::check(
            &mut s,
            "smallest subnormal 2^-24",
            f64_to_f16_bits(2.0_f64.powi(-24)) == 0x0001,
        );
        Self::check(
            &mut s,
            "ties-to-even 1.0 + 2^-11 -> 1.0",
            f64_to_f16_bits(1.0 + 2.0_f64.powi(-11)) == 0x3C00,
        );
        s
    }

    fn run_e15_regexp_v() -> ConformanceCategorySummary {
        let mut s = ConformanceCategorySummary {
            code: "E-15",
            title: "RegExp /v Unicode Sets & RegExp.escape",
            passed: 0,
            failed: 0,
            failures: Vec::new(),
        };
        let eval = UnicodeSetEvaluator::new();
        let diff_ok = eval
            .eval_pattern("[[a-z]--[aeiou]]")
            .map(|v| v.contains_char('b') && !v.contains_char('a'))
            .unwrap_or(false);
        Self::check(&mut s, "Set subtraction [[a-z]--[aeiou]]", diff_ok);
        let inter_ok = eval
            .eval_pattern("[[a-f]&&[d-z]]")
            .map(|v| v.contains_char('d') && !v.contains_char('a'))
            .unwrap_or(false);
        Self::check(&mut s, "Set intersection [[a-f]&&[d-z]]", inter_ok);
        Self::check(
            &mut s,
            "RegExp.escape leading alnum",
            RegExpEscape::escape("a.b") == "\\x61\\.b",
        );
        let dup_ok = DuplicateNamedGroupValidator::validate("(?<x>a)|(?<x>b)").is_ok()
            && DuplicateNamedGroupValidator::validate("(?<x>a)(?<x>b)").is_err();
        Self::check(&mut s, "Duplicate named capture groups", dup_ok);
        s
    }

    fn run_e16_es2025_builtins() -> ConformanceCategorySummary {
        let mut s = ConformanceCategorySummary {
            code: "E-16",
            title: "ES2025/2026 Built-Ins",
            passed: 0,
            failed: 0,
            failures: Vec::new(),
        };
        Self::check(
            &mut s,
            "Math.sumPrecise cancellation [1e20, 1, -1e20] == 1",
            MathSumPrecise::sum_slice(&[1e20, 1.0, -1e20]) == 1.0,
        );
        let mut coord = PromiseTryCoordinator::new();
        let p = coord.promise_try(RealmId(1), &[], |_| {
            PromiseTryOutcome::Throw(ConformanceValue::String("boom".to_string()))
        });
        Self::check(
            &mut s,
            "Promise.try captures synchronous throw",
            matches!(coord.state(p), Some(PromiseState::Rejected(_))),
        );
        let err = ErrorIsErrorClassifier::create_error(
            1,
            RealmId(2),
            ErrorBrandKind::TypeError,
            "bad",
            None,
        );
        Self::check(
            &mut s,
            "Error.isError cross-realm",
            ErrorIsErrorClassifier::is_error(&err),
        );
        s
    }

    fn run_e17_early_errors() -> ConformanceCategorySummary {
        let mut s = ConformanceCategorySummary {
            code: "E-17",
            title: "Unicode Identifiers & Strict-Mode Early Errors",
            passed: 0,
            failed: 0,
            failures: Vec::new(),
        };
        Self::check(
            &mut s,
            "Unicode identifier with escape",
            EsIdentifierValidator::is_valid_identifier_name("\\u0061bc"),
        );
        let fn_unit = FunctionCheckUnit {
            name: "f".to_string(),
            enclosing_strict: true,
            is_simple_parameter_list: true,
            parameters: vec!["a".to_string(), "a".to_string()],
            contains_with_statement: true,
            ..Default::default()
        };
        let errs = EarlyErrorChecker::check_function(&fn_unit);
        Self::check(&mut s, "Strict duplicate param & with", errs.len() == 2);
        let cls = ClassCheckUnit {
            name: "C".to_string(),
            private_references: vec!["#missing".to_string()],
            ..Default::default()
        };
        let cls_errs = EarlyErrorChecker::check_class(&cls, &HashSet::new());
        Self::check(
            &mut s,
            "Undeclared private field #missing",
            cls_errs.len() == 1,
        );
        s
    }
}
