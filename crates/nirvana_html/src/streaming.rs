//! Incremental byte-streaming HTML5 parser, speculative preload scanner,
//! parser-blocking script pause/resume, `document.write()` re-entrant insertion,
//! and first-paint `DomPatch` emission.
//!
//! Written in 100% safe Rust (`#![forbid(unsafe_code)]`) following the WHATWG HTML
//! Living Standard (§13.2.3 input byte stream, §13.2.5 tokenization, §13.2.6 tree
//! construction, and §4.12.1.1 script processing model).

use std::collections::{HashSet, VecDeque};

use nirvana_dom::node::NodeData;
use nirvana_dom::{DomTree, Namespace, NodeId, QuirksMode};

use crate::entities::{match_longest_named_str, numeric_reference_char};
use crate::token::{DoctypeData, TagData};

/// Streaming token with batched text runs for high-throughput incremental parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamToken {
    Doctype(DoctypeData),
    StartTag(TagData),
    EndTag(TagData),
    Comment(String),
    Text(String),
    Eof,
}

// ============================================================================
// 1. Byte-Stream Charset Sniffing & Incremental Decoding (§13.2.3)
// ============================================================================

/// Supported character encodings for the HTML byte stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf16Le,
    Utf16Be,
    Windows1252,
}

impl TextEncoding {
    /// Canonical WHATWG Encoding Standard name.
    pub fn canonical_name(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16LE",
            Self::Utf16Be => "UTF-16BE",
            Self::Windows1252 => "windows-1252",
        }
    }

    /// Maps an ASCII charset label (per WHATWG Encoding Standard §4.2) to a supported encoding.
    pub fn from_label(raw: &str) -> Option<Self> {
        let label = raw.trim().to_ascii_lowercase();
        match label.as_str() {
            "utf-8" | "utf8" | "unicode-1-1-utf-8" | "unicode11utf8" | "unicode20utf8"
            | "x-unicode20utf8" => Some(Self::Utf8),
            "utf-16le" | "utf-16" | "ucs-2" | "unicode" | "unicodefeff" | "csunicode"
            | "iso-10646-ucs-2" => Some(Self::Utf16Le),
            "utf-16be" | "unicodefffe" => Some(Self::Utf16Be),
            "windows-1252" | "cp1252" | "x-cp1252" | "latin1" | "latin-1" | "iso-8859-1"
            | "iso8859-1" | "iso88591" | "iso_8859-1" | "iso_8859-1:1987" | "l1" | "ibm819"
            | "cp819" | "us-ascii" | "ascii" | "ansi_x3.4-1968" | "csisolatin1" => {
                Some(Self::Windows1252)
            }
            _ => None,
        }
    }
}

/// How the active character encoding was determined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CharsetSource {
    /// Default fallback (UTF-8).
    Default,
    /// Explicit transport-level header (e.g. HTTP `Content-Type: text/html; charset=...`).
    Transport,
    /// Byte Order Mark at the start of the stream (`EF BB BF`, `FF FE`, `FE FF`).
    Bom,
    /// `<meta charset="...">` or `<meta http-equiv="Content-Type" ...>` prescan.
    MetaTag,
}

/// WHATWG Encoding Standard Windows-1252 mapping for bytes `0x80..=0x9F`.
const WINDOWS_1252_C1: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

/// Maximum number of leading bytes inspected for BOM and `<meta charset>` prescan (§13.2.3.2).
const PRESCAN_LIMIT: usize = 1024;
const REPLACEMENT_CHAR: char = '\u{FFFD}';

/// Incremental byte-to-char decoder with BOM sniffing, `<meta charset>` prescan,
/// split multi-byte UTF-8/UTF-16 boundary recovery, and cross-chunk CR/LF normalization.
#[derive(Debug, Clone)]
pub struct IncrementalDecoder {
    encoding: TextEncoding,
    source: CharsetSource,
    /// True once BOM / `<meta>` sniffing has finalized the encoding.
    decided: bool,
    /// Leading raw bytes buffered during BOM + `<meta>` prescan.
    sniff_buf: Vec<u8>,
    /// Trailing incomplete UTF-8 or UTF-16 byte sequence carried across chunks.
    pending_bytes: Vec<u8>,
    /// Pending high surrogate in UTF-16 decoding.
    pending_high_surrogate: Option<u16>,
    /// True when the previous chunk ended with `\r` (so a leading `\n` in the next chunk is eaten).
    pending_cr: bool,
    /// Total raw bytes pushed into this decoder.
    total_bytes: usize,
    /// Total Unicode scalar values produced.
    total_chars: usize,
}

impl Default for IncrementalDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl IncrementalDecoder {
    /// Creates a decoder that sniffs BOM and `<meta charset>` before falling back to UTF-8.
    pub fn new() -> Self {
        Self {
            encoding: TextEncoding::Utf8,
            source: CharsetSource::Default,
            decided: false,
            sniff_buf: Vec::new(),
            pending_bytes: Vec::new(),
            pending_high_surrogate: None,
            pending_cr: false,
            total_bytes: 0,
            total_chars: 0,
        }
    }

    /// Creates a decoder with an explicit transport-layer encoding (e.g. HTTP Content-Type).
    /// A BOM in the byte stream still takes precedence per WHATWG Encoding Standard.
    pub fn with_transport_encoding(encoding: TextEncoding) -> Self {
        Self {
            encoding,
            source: CharsetSource::Transport,
            decided: false,
            sniff_buf: Vec::new(),
            pending_bytes: Vec::new(),
            pending_high_surrogate: None,
            pending_cr: false,
            total_bytes: 0,
            total_chars: 0,
        }
    }

    pub fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    pub fn charset_source(&self) -> CharsetSource {
        self.source
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn total_chars(&self) -> usize {
        self.total_chars
    }

    /// Feeds a chunk of raw bytes and appends any decoded, newline-normalized text into `out`.
    pub fn push_bytes(&mut self, bytes: &[u8], out: &mut String) {
        self.total_bytes += bytes.len();
        if bytes.is_empty() {
            return;
        }
        if !self.decided {
            self.sniff_buf.extend_from_slice(bytes);
            if self.try_decide_encoding(false) {
                let buffered = std::mem::take(&mut self.sniff_buf);
                self.decode_slice(&buffered, out, false);
            }
            return;
        }
        self.decode_slice(bytes, out, false);
    }

    /// Signals EOF on the byte stream, flushing any buffered prescan bytes, trailing
    /// incomplete UTF-8/UTF-16 sequences (as U+FFFD), and pending `\r`.
    pub fn finish(&mut self, out: &mut String) {
        if !self.decided {
            self.try_decide_encoding(true);
            let buffered = std::mem::take(&mut self.sniff_buf);
            self.decode_slice(&buffered, out, true);
        } else {
            self.decode_slice(&[], out, true);
        }
        if self.pending_cr {
            self.pending_cr = false;
            out.push('\n');
            self.total_chars += 1;
        }
    }

    /// Attempts to finalize the encoding from BOM or `<meta>` prescan.
    /// Returns `true` when ready to start decoding `self.sniff_buf`.
    fn try_decide_encoding(&mut self, eof: bool) -> bool {
        // 1. Check BOM once we have at least 3 bytes or EOF.
        if self.sniff_buf.len() >= 3 || eof {
            if self.sniff_buf.starts_with(&[0xEF, 0xBB, 0xBF]) {
                self.encoding = TextEncoding::Utf8;
                self.source = CharsetSource::Bom;
                self.sniff_buf.drain(..3);
                self.decided = true;
                return true;
            }
            if self.sniff_buf.starts_with(&[0xFF, 0xFE]) {
                self.encoding = TextEncoding::Utf16Le;
                self.source = CharsetSource::Bom;
                self.sniff_buf.drain(..2);
                self.decided = true;
                return true;
            }
            if self.sniff_buf.starts_with(&[0xFE, 0xFF]) {
                self.encoding = TextEncoding::Utf16Be;
                self.source = CharsetSource::Bom;
                self.sniff_buf.drain(..2);
                self.decided = true;
                return true;
            }
            // Transport encoding overrides `<meta>` sniffing once BOM is ruled out.
            if self.source == CharsetSource::Transport {
                self.decided = true;
                return true;
            }
        } else {
            return false;
        }

        // 2. Prescan for `<meta charset=...>` or `<meta http-equiv="Content-Type" ...>`.
        if let Some(meta_enc) = prescan_meta_charset(&self.sniff_buf) {
            // Per WHATWG HTML §13.2.3.2, a `<meta>` declaring UTF-16 in an ASCII-compatible
            // byte stream maps to UTF-8.
            self.encoding = match meta_enc {
                TextEncoding::Utf16Le | TextEncoding::Utf16Be => TextEncoding::Utf8,
                other => other,
            };
            self.source = CharsetSource::MetaTag;
            self.decided = true;
            return true;
        }

        // 3. If we've seen `</head>` or `<body>` or reached PRESCAN_LIMIT or EOF, decide now.
        if eof
            || self.sniff_buf.len() >= PRESCAN_LIMIT
            || contains_ascii_ci(&self.sniff_buf, b"</head")
            || contains_ascii_ci(&self.sniff_buf, b"<body")
        {
            self.decided = true;
            return true;
        }

        // 4. If no `<` or `<meta` is in progress and we have a full chunk of non-head content,
        // wait up to PRESCAN_LIMIT unless EOF arrives.
        false
    }

    fn decode_slice(&mut self, bytes: &[u8], out: &mut String, eof: bool) {
        match self.encoding {
            TextEncoding::Utf8 => self.decode_utf8(bytes, out, eof),
            TextEncoding::Windows1252 => self.decode_windows1252(bytes, out),
            TextEncoding::Utf16Le => self.decode_utf16(bytes, out, true, eof),
            TextEncoding::Utf16Be => self.decode_utf16(bytes, out, false, eof),
        }
    }

    fn push_normalized_char(&mut self, ch: char, out: &mut String) {
        if self.pending_cr {
            self.pending_cr = false;
            if ch == '\n' {
                out.push('\n');
                self.total_chars += 1;
                return;
            } else {
                out.push('\n');
                self.total_chars += 1;
            }
        }
        if ch == '\r' {
            self.pending_cr = true;
        } else {
            out.push(ch);
            self.total_chars += 1;
        }
    }

    fn push_normalized_str(&mut self, s: &str, out: &mut String) {
        if !self.pending_cr && memchr::memchr(b'\r', s.as_bytes()).is_none() {
            out.push_str(s);
            self.total_chars += s.chars().count();
            return;
        }
        for ch in s.chars() {
            self.push_normalized_char(ch, out);
        }
    }

    /// Incremental UTF-8 decoder with exact split-sequence boundary recovery and
    /// WHATWG maximal-subpart U+FFFD replacement for malformed byte sequences.
    fn decode_utf8(&mut self, bytes: &[u8], out: &mut String, eof: bool) {
        let mut combined_owned;
        let data: &[u8] = if self.pending_bytes.is_empty() {
            bytes
        } else {
            combined_owned = std::mem::take(&mut self.pending_bytes);
            combined_owned.extend_from_slice(bytes);
            &combined_owned
        };

        let mut i = 0;
        while i < data.len() {
            match std::str::from_utf8(&data[i..]) {
                Ok(valid) => {
                    self.push_normalized_str(valid, out);
                    i = data.len();
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&data[i..i + valid_up_to]) {
                            self.push_normalized_str(valid, out);
                        }
                        i += valid_up_to;
                    }
                    match err.error_len() {
                        Some(bad_len) => {
                            // Definitely malformed sequence: emit U+FFFD and advance past maximal subpart.
                            self.push_normalized_char(REPLACEMENT_CHAR, out);
                            i += bad_len;
                        }
                        None => {
                            // Incomplete multi-byte UTF-8 sequence at end of chunk.
                            if eof {
                                self.push_normalized_char(REPLACEMENT_CHAR, out);
                                i = data.len();
                            } else {
                                self.pending_bytes.extend_from_slice(&data[i..]);
                                i = data.len();
                            }
                        }
                    }
                }
            }
        }
    }

    fn decode_windows1252(&mut self, bytes: &[u8], out: &mut String) {
        for &b in bytes {
            let ch = if (0x80..=0x9F).contains(&b) {
                WINDOWS_1252_C1[(b - 0x80) as usize]
            } else {
                b as char
            };
            self.push_normalized_char(ch, out);
        }
    }

    fn decode_utf16(&mut self, bytes: &[u8], out: &mut String, little_endian: bool, eof: bool) {
        let mut combined_owned;
        let data: &[u8] = if self.pending_bytes.is_empty() {
            bytes
        } else {
            combined_owned = std::mem::take(&mut self.pending_bytes);
            combined_owned.extend_from_slice(bytes);
            &combined_owned
        };

        let mut i = 0;
        while i + 1 < data.len() {
            let unit = if little_endian {
                u16::from_le_bytes([data[i], data[i + 1]])
            } else {
                u16::from_be_bytes([data[i], data[i + 1]])
            };
            i += 2;

            if let Some(high) = self.pending_high_surrogate.take() {
                if (0xDC00..=0xDFFF).contains(&unit) {
                    let cp = 0x10000 + (((high as u32 - 0xD800) << 10) | (unit as u32 - 0xDC00));
                    let ch = char::from_u32(cp).unwrap_or(REPLACEMENT_CHAR);
                    self.push_normalized_char(ch, out);
                    continue;
                } else {
                    // Unpaired high surrogate followed by non-low-surrogate.
                    self.push_normalized_char(REPLACEMENT_CHAR, out);
                }
            }

            if (0xD800..=0xDBFF).contains(&unit) {
                self.pending_high_surrogate = Some(unit);
            } else if (0xDC00..=0xDFFF).contains(&unit) {
                // Lone low surrogate.
                self.push_normalized_char(REPLACEMENT_CHAR, out);
            } else {
                let ch = char::from_u32(unit as u32).unwrap_or(REPLACEMENT_CHAR);
                self.push_normalized_char(ch, out);
            }
        }

        if i < data.len() {
            if eof {
                if self.pending_high_surrogate.take().is_some() {
                    self.push_normalized_char(REPLACEMENT_CHAR, out);
                }
                self.push_normalized_char(REPLACEMENT_CHAR, out);
            } else {
                self.pending_bytes.push(data[i]);
            }
        } else if eof && self.pending_high_surrogate.take().is_some() {
            self.push_normalized_char(REPLACEMENT_CHAR, out);
        }
    }
}

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() || haystack.len() < needle_lower.len() {
        return false;
    }
    haystack.windows(needle_lower.len()).any(|w| {
        w.iter()
            .zip(needle_lower.iter())
            .all(|(&a, &b)| a.to_ascii_lowercase() == b)
    })
}

/// Prescans up to 1024 leading bytes for `<meta charset="...">` or
/// `<meta http-equiv="Content-Type" content="...; charset=...">` (HTML Living Standard §13.2.3.2).
pub fn prescan_meta_charset(bytes: &[u8]) -> Option<TextEncoding> {
    let limit = bytes.len().min(PRESCAN_LIMIT);
    let data = &bytes[..limit];
    let mut i = 0;

    while i < data.len() {
        if data[i] != b'<' {
            i += 1;
            continue;
        }
        // Skip HTML comments `<!-- ... -->`
        if i + 3 < data.len() && &data[i..i + 4] == b"<!--" {
            i += 4;
            while i + 2 < data.len() {
                if &data[i..i + 3] == b"-->" {
                    i += 3;
                    break;
                }
                i += 1;
            }
            continue;
        }
        // Check for `<meta` followed by ASCII whitespace or `/`.
        if i + 5 < data.len()
            && data[i + 1].eq_ignore_ascii_case(&b'm')
            && data[i + 2].eq_ignore_ascii_case(&b'e')
            && data[i + 3].eq_ignore_ascii_case(&b't')
            && data[i + 4].eq_ignore_ascii_case(&b'a')
            && matches!(data[i + 5], b' ' | b'\t' | b'\n' | b'\r' | 0x0C | b'/')
        {
            i += 5;
            let mut got_pragma = false;
            let mut need_pragma: Option<bool> = None;
            let mut charset_val: Option<String> = None;

            // Parse attributes until `>` or EOF.
            while i < data.len() {
                while i < data.len() && matches!(data[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0C | b'/') {
                    i += 1;
                }
                if i >= data.len() || data[i] == b'>' {
                    if i < data.len() {
                        i += 1;
                    }
                    break;
                }
                let name_start = i;
                while i < data.len()
                    && !matches!(data[i], b'=' | b'>' | b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
                {
                    i += 1;
                }
                let attr_name = String::from_utf8_lossy(&data[name_start..i]).to_ascii_lowercase();
                while i < data.len() && matches!(data[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0C) {
                    i += 1;
                }
                let mut attr_val = String::new();
                if i < data.len() && data[i] == b'=' {
                    i += 1;
                    while i < data.len() && matches!(data[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0C) {
                        i += 1;
                    }
                    if i < data.len() && (data[i] == b'"' || data[i] == b'\'') {
                        let quote = data[i];
                        i += 1;
                        let vstart = i;
                        while i < data.len() && data[i] != quote {
                            i += 1;
                        }
                        attr_val = String::from_utf8_lossy(&data[vstart..i]).into_owned();
                        if i < data.len() {
                            i += 1;
                        }
                    } else {
                        let vstart = i;
                        while i < data.len()
                            && !matches!(data[i], b'>' | b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
                        {
                            i += 1;
                        }
                        attr_val = String::from_utf8_lossy(&data[vstart..i]).into_owned();
                    }
                }

                match attr_name.as_str() {
                    "http-equiv" => {
                        if attr_val.trim().eq_ignore_ascii_case("content-type") {
                            got_pragma = true;
                        }
                    }
                    "content" => {
                        if charset_val.is_none() {
                            if let Some(extracted) = extract_charset_from_content(&attr_val) {
                                charset_val = Some(extracted);
                                need_pragma = Some(true);
                            }
                        }
                    }
                    "charset" => {
                        charset_val = Some(attr_val.trim().to_string());
                        need_pragma = Some(false);
                    }
                    _ => {}
                }
            }

            if let Some(need) = need_pragma {
                if !need || got_pragma {
                    if let Some(ref label) = charset_val {
                        if let Some(enc) = TextEncoding::from_label(label) {
                            return Some(enc);
                        }
                    }
                }
            }
            continue;
        }
        i += 1;
    }

    None
}

/// Extracts `charset=...` from an HTTP `Content-Type` style attribute value (§13.2.3.2).
fn extract_charset_from_content(content: &str) -> Option<String> {
    let lower = content.to_ascii_lowercase();
    let idx = lower.find("charset")?;
    let rest = content[idx + 7..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"').unwrap_or(stripped.len());
        Some(stripped[..end].trim().to_string())
    } else if let Some(stripped) = rest.strip_prefix('\'') {
        let end = stripped.find('\'').unwrap_or(stripped.len());
        Some(stripped[..end].trim().to_string())
    } else {
        let end = rest
            .find(|c: char| c.is_ascii_whitespace() || c == ';')
            .unwrap_or(rest.len());
        let val = rest[..end].trim();
        if val.is_empty() {
            None
        } else {
            Some(val.to_string())
        }
    }
}

// ============================================================================
// 2. Speculative Preload Scanner (Incremental Subresource Discovery)
// ============================================================================

/// Kind of subresource discovered by the speculative preload scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    Stylesheet,
    Script,
    ModuleScript,
    Image,
    Font,
    Preload,
    Preconnect,
    DnsPrefetch,
    ModulePreload,
    Iframe,
    Media,
    BaseHref,
}

/// Fetch priority hint (`fetchpriority="high|low|auto"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FetchPriority {
    High,
    Low,
    #[default]
    Auto,
}

/// CORS mode (`crossorigin="anonymous|use-credentials"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrossOriginMode {
    Anonymous,
    UseCredentials,
}

/// A parsed candidate from an HTML `srcset` or `imagesrcset` attribute.
#[derive(Debug, Clone, PartialEq)]
pub struct SrcsetCandidate {
    pub url: String,
    pub width: Option<u32>,
    pub density: Option<f32>,
}

/// A single subresource discovered by the speculative preload scanner.
#[derive(Debug, Clone, PartialEq)]
pub struct PreloadResource {
    pub kind: ResourceKind,
    pub url: String,
    pub as_type: Option<String>,
    pub crossorigin: Option<CrossOriginMode>,
    pub integrity: Option<String>,
    pub media: Option<String>,
    pub fetch_priority: FetchPriority,
    pub is_async: bool,
    pub is_defer: bool,
    pub srcset: Vec<SrcsetCandidate>,
}

impl PreloadResource {
    fn simple(kind: ResourceKind, url: String) -> Self {
        Self {
            kind,
            url,
            as_type: None,
            crossorigin: None,
            integrity: None,
            media: None,
            fetch_priority: FetchPriority::Auto,
            is_async: false,
            is_defer: false,
            srcset: Vec::new(),
        }
    }
}

/// Parses an HTML `srcset` attribute into candidate URLs and width/density descriptors.
pub fn parse_srcset(raw: &str) -> Vec<SrcsetCandidate> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // Skip leading whitespace and commas.
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        // Parse URL (stops at whitespace, or comma if URL doesn't end with data:).
        let url_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            if bytes[i] == b',' {
                // Allow comma inside `data:...;base64,...` URLs.
                let prefix = &raw[url_start..i];
                if !prefix.starts_with("data:") {
                    break;
                }
            }
            i += 1;
        }
        let url = raw[url_start..i].trim_end_matches(',').trim().to_string();
        let mut ended_with_comma = i < bytes.len() && bytes[i] == b',';
        if ended_with_comma {
            i += 1;
        }

        let mut width = None;
        let mut density = None;

        if !ended_with_comma {
            // Parse descriptors until `,` or end.
            let desc_start = i;
            let mut paren_depth = 0u32;
            while i < bytes.len() {
                match bytes[i] {
                    b'(' => paren_depth += 1,
                    b')' => paren_depth = paren_depth.saturating_sub(1),
                    b',' if paren_depth == 0 => {
                        ended_with_comma = true;
                        break;
                    }
                    _ => {}
                }
                i += 1;
            }
            let desc_str = raw[desc_start..i].trim();
            if ended_with_comma && i < bytes.len() {
                i += 1;
            }
            for token in desc_str.split_ascii_whitespace() {
                if let Some(w_str) = token.strip_suffix('w') {
                    if let Ok(w) = w_str.parse::<u32>() {
                        if w > 0 {
                            width = Some(w);
                        }
                    }
                } else if let Some(x_str) = token.strip_suffix('x') {
                    if let Ok(x) = x_str.parse::<f32>() {
                        if x > 0.0 && x.is_finite() {
                            density = Some(x);
                        }
                    }
                }
            }
        }

        if !url.is_empty() {
            out.push(SrcsetCandidate {
                url,
                width,
                density,
            });
        }
    }

    out
}

/// Incremental speculative preload scanner that runs ahead of the main parser
/// (including while the main parser is blocked on a synchronous `<script>`).
#[derive(Debug, Clone)]
pub struct PreloadScanner {
    tokenizer: StreamingTokenizer,
    scripting_enabled: bool,
    template_depth: usize,
    in_noscript: bool,
    in_picture: bool,
    base_href: Option<String>,
    seen: HashSet<(ResourceKind, String)>,
    discovered: VecDeque<PreloadResource>,
    total_discovered: usize,
}

impl Default for PreloadScanner {
    fn default() -> Self {
        Self::new(true)
    }
}

impl PreloadScanner {
    pub fn new(scripting_enabled: bool) -> Self {
        Self {
            tokenizer: StreamingTokenizer::new(),
            scripting_enabled,
            template_depth: 0,
            in_noscript: false,
            in_picture: false,
            base_href: None,
            seen: HashSet::new(),
            discovered: VecDeque::new(),
            total_discovered: 0,
        }
    }

    pub fn base_href(&self) -> Option<&str> {
        self.base_href.as_deref()
    }

    pub fn total_discovered(&self) -> usize {
        self.total_discovered
    }

    /// Feeds decoded HTML characters into the speculative scanner.
    pub fn push_str(&mut self, text: &str) {
        self.tokenizer.push_str(text);
        self.pump(false);
    }

    /// Signals EOF on the speculative scanner.
    pub fn finish(&mut self) {
        self.tokenizer.finish();
        self.pump(true);
    }

    /// Drains all newly discovered preload resources in discovery order.
    pub fn drain_resources(&mut self) -> Vec<PreloadResource> {
        self.discovered.drain(..).collect()
    }

    /// Peeks at queued resources without draining.
    pub fn pending_resources(&self) -> &VecDeque<PreloadResource> {
        &self.discovered
    }

    fn pump(&mut self, eof: bool) {
        loop {
            match self.tokenizer.next_token() {
                TokenizerStep::Token(tok) => {
                    let is_eof = matches!(tok, StreamToken::Eof);
                    self.inspect_token(tok);
                    if is_eof {
                        break;
                    }
                }
                TokenizerStep::NeedMoreInput => {
                    if eof {
                        break;
                    }
                    break;
                }
            }
        }
    }

    fn record(&mut self, res: PreloadResource) {
        if res.url.is_empty() {
            return;
        }
        let key = (res.kind, res.url.clone());
        if self.seen.insert(key) {
            self.total_discovered += 1;
            self.discovered.push_back(res);
        }
    }

    fn inspect_token(&mut self, tok: StreamToken) {
        match tok {
            StreamToken::StartTag(tag) => {
                let name = tag.name.as_str();
                // Switch tokenizer content model for raw-text elements so `<img` inside
                // `<script>` or `<style>` is never falsely scanned.
                if name.eq_ignore_ascii_case("script") {
                    self.tokenizer.set_state(TokenizerState::ScriptData);
                } else if name.eq_ignore_ascii_case("style")
                    || name.eq_ignore_ascii_case("xmp")
                    || name.eq_ignore_ascii_case("iframe")
                    || name.eq_ignore_ascii_case("noembed")
                    || name.eq_ignore_ascii_case("noframes")
                {
                    self.tokenizer.set_state(TokenizerState::Rawtext);
                } else if name.eq_ignore_ascii_case("title") || name.eq_ignore_ascii_case("textarea")
                {
                    self.tokenizer.set_state(TokenizerState::Rcdata);
                } else if name.eq_ignore_ascii_case("noscript") && self.scripting_enabled {
                    self.tokenizer.set_state(TokenizerState::Rawtext);
                    self.in_noscript = true;
                    return;
                }

                if name.eq_ignore_ascii_case("template") {
                    self.template_depth += 1;
                    return;
                }
                if name.eq_ignore_ascii_case("noscript") {
                    self.in_noscript = true;
                    return;
                }
                if name.eq_ignore_ascii_case("picture") {
                    self.in_picture = true;
                    return;
                }
                if self.template_depth > 0 || (self.in_noscript && self.scripting_enabled) {
                    return;
                }

                let attr = |k: &str| -> Option<&str> {
                    tag.attributes
                        .iter()
                        .find(|(ak, _)| ak.eq_ignore_ascii_case(k))
                        .map(|(_, v)| v.trim())
                        .filter(|v| !v.is_empty())
                };
                let has_attr = |k: &str| -> bool {
                    tag.attributes.iter().any(|(ak, _)| ak.eq_ignore_ascii_case(k))
                };
                let parse_crossorigin = || -> Option<CrossOriginMode> {
                    if !has_attr("crossorigin") {
                        return None;
                    }
                    match attr("crossorigin").unwrap_or("").to_ascii_lowercase().as_str() {
                        "use-credentials" => Some(CrossOriginMode::UseCredentials),
                        _ => Some(CrossOriginMode::Anonymous),
                    }
                };
                let parse_priority = || -> FetchPriority {
                    match attr("fetchpriority").unwrap_or("").to_ascii_lowercase().as_str() {
                        "high" => FetchPriority::High,
                        "low" => FetchPriority::Low,
                        _ => FetchPriority::Auto,
                    }
                };

                if name.eq_ignore_ascii_case("base") {
                    if self.base_href.is_none() {
                        if let Some(href) = attr("href") {
                            self.base_href = Some(href.to_string());
                            self.record(PreloadResource::simple(
                                ResourceKind::BaseHref,
                                href.to_string(),
                            ));
                        }
                    }
                } else if name.eq_ignore_ascii_case("link") {
                    let rel = attr("rel").unwrap_or("").to_ascii_lowercase();
                    let rel_tokens: Vec<&str> = rel.split_ascii_whitespace().collect();
                    let href = attr("href").map(str::to_string);
                    let as_type = attr("as").map(|s| s.to_ascii_lowercase());
                    let crossorigin = parse_crossorigin();
                    let integrity = attr("integrity").map(str::to_string);
                    let media = attr("media").map(str::to_string);
                    let fetch_priority = parse_priority();

                    if rel_tokens.contains(&"stylesheet") {
                        if let Some(url) = href {
                            let mut r = PreloadResource::simple(ResourceKind::Stylesheet, url);
                            r.crossorigin = crossorigin;
                            r.integrity = integrity;
                            r.media = media;
                            r.fetch_priority = fetch_priority;
                            self.record(r);
                        }
                    } else if rel_tokens.contains(&"preload") {
                        let srcset = attr("imagesrcset")
                            .map(parse_srcset)
                            .unwrap_or_default();
                        let url = href
                            .or_else(|| srcset.first().map(|c| c.url.clone()))
                            .unwrap_or_default();
                        if !url.is_empty() {
                            let kind = match as_type.as_deref() {
                                Some("font") => ResourceKind::Font,
                                _ => ResourceKind::Preload,
                            };
                            let mut r = PreloadResource::simple(kind, url);
                            r.as_type = as_type;
                            r.crossorigin = crossorigin;
                            r.integrity = integrity;
                            r.media = media;
                            r.fetch_priority = fetch_priority;
                            r.srcset = srcset;
                            self.record(r);
                        }
                    } else if rel_tokens.contains(&"modulepreload") {
                        if let Some(url) = href {
                            let mut r = PreloadResource::simple(ResourceKind::ModulePreload, url);
                            r.crossorigin = crossorigin;
                            r.integrity = integrity;
                            r.fetch_priority = fetch_priority;
                            self.record(r);
                        }
                    } else if rel_tokens.contains(&"preconnect") {
                        if let Some(url) = href {
                            let mut r = PreloadResource::simple(ResourceKind::Preconnect, url);
                            r.crossorigin = crossorigin;
                            self.record(r);
                        }
                    } else if rel_tokens.contains(&"dns-prefetch") {
                        if let Some(url) = href {
                            self.record(PreloadResource::simple(ResourceKind::DnsPrefetch, url));
                        }
                    }
                } else if name.eq_ignore_ascii_case("script") {
                    if let Some(src) = attr("src") {
                        let is_module = attr("type")
                            .is_some_and(|t| t.eq_ignore_ascii_case("module"));
                        let kind = if is_module {
                            ResourceKind::ModuleScript
                        } else {
                            ResourceKind::Script
                        };
                        let mut r = PreloadResource::simple(kind, src.to_string());
                        r.crossorigin = parse_crossorigin();
                        r.integrity = attr("integrity").map(str::to_string);
                        r.fetch_priority = parse_priority();
                        r.is_async = has_attr("async");
                        r.is_defer = has_attr("defer");
                        self.record(r);
                    }
                } else if name.eq_ignore_ascii_case("img") {
                    let srcset = attr("srcset").map(parse_srcset).unwrap_or_default();
                    let primary = attr("src")
                        .map(str::to_string)
                        .or_else(|| srcset.first().map(|c| c.url.clone()));
                    if let Some(url) = primary {
                        let mut r = PreloadResource::simple(ResourceKind::Image, url);
                        r.crossorigin = parse_crossorigin();
                        r.fetch_priority = parse_priority();
                        r.srcset = srcset.clone();
                        self.record(r);
                    }
                    for cand in srcset {
                        let mut r = PreloadResource::simple(ResourceKind::Image, cand.url);
                        r.crossorigin = parse_crossorigin();
                        r.fetch_priority = parse_priority();
                        self.record(r);
                    }
                } else if name.eq_ignore_ascii_case("source") && self.in_picture {
                    let srcset = attr("srcset").map(parse_srcset).unwrap_or_default();
                    for cand in srcset {
                        let mut r = PreloadResource::simple(ResourceKind::Image, cand.url);
                        r.media = attr("media").map(str::to_string);
                        self.record(r);
                    }
                } else if name.eq_ignore_ascii_case("iframe") {
                    if let Some(src) = attr("src") {
                        let mut r = PreloadResource::simple(ResourceKind::Iframe, src.to_string());
                        r.fetch_priority = parse_priority();
                        self.record(r);
                    }
                } else if name.eq_ignore_ascii_case("video") || name.eq_ignore_ascii_case("audio") {
                    if let Some(poster) = attr("poster") {
                        self.record(PreloadResource::simple(
                            ResourceKind::Image,
                            poster.to_string(),
                        ));
                    }
                    if let Some(src) = attr("src") {
                        self.record(PreloadResource::simple(
                            ResourceKind::Media,
                            src.to_string(),
                        ));
                    }
                }
            }
            StreamToken::EndTag(tag) => {
                if tag.name.eq_ignore_ascii_case("template") {
                    self.template_depth = self.template_depth.saturating_sub(1);
                } else if tag.name.eq_ignore_ascii_case("noscript") {
                    self.in_noscript = false;
                } else if tag.name.eq_ignore_ascii_case("picture") {
                    self.in_picture = false;
                }
            }
            _ => {}
        }
    }
}

// ============================================================================
// 3. Incremental Streaming HTML5 Tokenizer (§13.2.5 + Re-entrant Insertion)
// ============================================================================

/// Result of advancing the streaming tokenizer by one step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenizerStep {
    Token(StreamToken),
    NeedMoreInput,
}

/// Tokenizer state machine states for `StreamingTokenizer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenizerState {
    Data,
    Rcdata,
    Rawtext,
    ScriptData,
    Plaintext,
    TagOpen,
    EndTagOpen,
    TagName,
    RcdataLessThanSign,
    RcdataEndTagOpen,
    RcdataEndTagName,
    RawtextLessThanSign,
    RawtextEndTagOpen,
    RawtextEndTagName,
    ScriptDataLessThanSign,
    ScriptDataEndTagOpen,
    ScriptDataEndTagName,
    ScriptDataEscapeStart,
    ScriptDataEscapeStartDash,
    ScriptDataEscaped,
    ScriptDataEscapedDash,
    ScriptDataEscapedDashDash,
    ScriptDataEscapedLessThanSign,
    ScriptDataEscapedEndTagOpen,
    ScriptDataEscapedEndTagName,
    BeforeAttributeName,
    AttributeName,
    AfterAttributeName,
    BeforeAttributeValue,
    AttributeValueDoubleQuoted,
    AttributeValueSingleQuoted,
    AttributeValueUnquoted,
    AfterAttributeValueQuoted,
    SelfClosingStartTag,
    BogusComment,
    MarkupDeclarationOpen,
    CommentStart,
    CommentStartDash,
    Comment,
    CommentEndDash,
    CommentEnd,
    Doctype,
    BeforeDoctypeName,
    DoctypeName,
    AfterDoctypeName,
    BogusDoctype,
    CdataSection,
    CdataSectionBracket,
    CdataSectionEnd,
    CharacterReference,
}

#[inline]
fn is_html_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{0C}' | ' ')
}

/// Incremental, chunk-resumable HTML5 tokenizer with a re-entrant insertion stack
/// for `document.write()`.
#[derive(Debug, Clone)]
pub struct StreamingTokenizer {
    /// Primary stream buffer of decoded characters not yet consumed.
    stream: VecDeque<char>,
    /// LIFO stack of `document.write()` injected buffers; always drained before `stream`.
    inserted: Vec<VecDeque<char>>,
    /// True once EOF has been signalled on the primary stream.
    eof: bool,
    /// True once `StreamToken::Eof` has been emitted.
    eof_emitted: bool,
    state: TokenizerState,
    return_state: TokenizerState,
    /// Pending characters accumulated as a single `StreamToken::Text` batch for throughput.
    text_buf: String,
    /// Current tag being constructed.
    cur_tag: Option<(bool, TagData)>, // (is_end_tag, TagData)
    cur_attr_name: String,
    cur_attr_val: String,
    has_attr: bool,
    /// Current comment or doctype being constructed.
    cur_comment: String,
    cur_doctype: DoctypeData,
    /// Temporary buffer for end-tag matching in RCDATA/RAWTEXT/ScriptData and char refs.
    temp_buf: String,
    /// Last emitted start tag name (for "appropriate end tag token" check).
    last_start_tag: String,
    /// Whether foreign CDATA sections (`<![CDATA[...]]>`) are allowed at the current position.
    allow_cdata: bool,
    /// Queue of ready tokens produced by a single step.
    pending_tokens: VecDeque<StreamToken>,
}

impl Default for StreamingTokenizer {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamingTokenizer {
    pub fn new() -> Self {
        Self {
            stream: VecDeque::new(),
            inserted: Vec::new(),
            eof: false,
            eof_emitted: false,
            state: TokenizerState::Data,
            return_state: TokenizerState::Data,
            text_buf: String::new(),
            cur_tag: None,
            cur_attr_name: String::new(),
            cur_attr_val: String::new(),
            has_attr: false,
            cur_comment: String::new(),
            cur_doctype: DoctypeData::new(""),
            temp_buf: String::new(),
            last_start_tag: String::new(),
            allow_cdata: false,
            pending_tokens: VecDeque::new(),
        }
    }

    pub fn set_state(&mut self, state: TokenizerState) {
        self.state = state;
    }

    pub fn state(&self) -> TokenizerState {
        self.state
    }

    pub fn set_allow_cdata(&mut self, allow: bool) {
        self.allow_cdata = allow;
    }

    /// Appends decoded characters to the tail of the primary input stream.
    pub fn push_str(&mut self, s: &str) {
        self.stream.extend(s.chars());
    }

    /// Inserts characters at the current insertion point (`document.write()`).
    /// Nested calls push onto the LIFO stack so they are tokenized before outer input.
    pub fn insert_at_insertion_point(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let mut normalized = VecDeque::with_capacity(s.len());
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\r' {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                normalized.push_back('\n');
            } else {
                normalized.push_back(c);
            }
        }
        self.inserted.push(normalized);
    }

    /// Signals EOF on the primary stream.
    pub fn finish(&mut self) {
        self.eof = true;
    }

    /// Number of buffered unconsumed characters (including `document.write()` buffers).
    pub fn buffered_chars(&self) -> usize {
        let ins: usize = self.inserted.iter().map(VecDeque::len).sum();
        ins + self.stream.len()
    }

    fn peek_char(&self, offset: usize) -> Option<char> {
        let mut rem = offset;
        for buf in self.inserted.iter().rev() {
            if rem < buf.len() {
                return buf.get(rem).copied();
            }
            rem -= buf.len();
        }
        self.stream.get(rem).copied()
    }

    fn consume_char(&mut self) -> Option<char> {
        while let Some(top) = self.inserted.last_mut() {
            if let Some(c) = top.pop_front() {
                if top.is_empty() {
                    self.inserted.pop();
                }
                return Some(c);
            }
            self.inserted.pop();
        }
        self.stream.pop_front()
    }

    fn push_back_char(&mut self, c: char) {
        if let Some(top) = self.inserted.last_mut() {
            top.push_front(c);
        } else {
            self.stream.push_front(c);
        }
    }

    fn at_eof(&self) -> bool {
        self.eof && self.buffered_chars() == 0
    }

    /// Checks whether the upcoming input starts with ASCII `needle` (case-insensitive if `ci`).
    /// Returns `Some(true)` if matched, `Some(false)` if mismatched, `None` if more input needed.
    fn starts_with_lookahead(&self, needle: &str, case_insensitive: bool) -> Option<bool> {
        let n_chars: Vec<char> = needle.chars().collect();
        for (idx, expected) in n_chars.iter().enumerate() {
            match self.peek_char(idx) {
                Some(actual) => {
                    let eq = if case_insensitive {
                        actual.eq_ignore_ascii_case(expected)
                    } else {
                        actual == *expected
                    };
                    if !eq {
                        return Some(false);
                    }
                }
                None => {
                    return if self.eof { Some(false) } else { None };
                }
            }
        }
        Some(true)
    }

    fn consume_n(&mut self, n: usize) {
        for _ in 0..n {
            let _ = self.consume_char();
        }
    }

    fn flush_text(&mut self) {
        if !self.text_buf.is_empty() {
            let text = std::mem::take(&mut self.text_buf);
            self.pending_tokens.push_back(StreamToken::Text(text));
        }
    }

    fn finish_attr(&mut self) {
        if self.has_attr {
            self.has_attr = false;
            let name = std::mem::take(&mut self.cur_attr_name);
            let val = std::mem::take(&mut self.cur_attr_val);
            if let Some((_, ref mut tag)) = self.cur_tag {
                if !tag.attributes.iter().any(|(k, _)| k == &name) {
                    tag.attributes.push((name, val));
                }
            }
        }
    }

    fn emit_current_tag(&mut self) {
        self.finish_attr();
        if let Some((is_end, tag)) = self.cur_tag.take() {
            if is_end {
                self.pending_tokens.push_back(StreamToken::EndTag(tag));
            } else {
                self.last_start_tag = tag.name.clone();
                self.pending_tokens.push_back(StreamToken::StartTag(tag));
            }
        }
    }

    fn emit_comment(&mut self) {
        let c = std::mem::take(&mut self.cur_comment);
        self.pending_tokens.push_back(StreamToken::Comment(c));
    }

    fn emit_doctype(&mut self) {
        let d = std::mem::replace(&mut self.cur_doctype, DoctypeData::new(""));
        self.pending_tokens.push_back(StreamToken::Doctype(d));
    }

    fn is_appropriate_end_tag(&self) -> bool {
        if let Some((true, ref tag)) = self.cur_tag {
            !self.last_start_tag.is_empty() && tag.name == self.last_start_tag
        } else {
            false
        }
    }

    fn append_char_to_return_target(&mut self, c: char) {
        match self.return_state {
            TokenizerState::AttributeValueDoubleQuoted
            | TokenizerState::AttributeValueSingleQuoted
            | TokenizerState::AttributeValueUnquoted => {
                self.cur_attr_val.push(c);
            }
            _ => {
                self.text_buf.push(c);
            }
        }
    }

    /// Produces the next HTML token, or `NeedMoreInput` if the current chunk ends
    /// mid-token and `finish()` has not been called yet.
    pub fn next_token(&mut self) -> TokenizerStep {
        loop {
            if let Some(tok) = self.pending_tokens.pop_front() {
                return TokenizerStep::Token(tok);
            }
            if self.eof_emitted {
                return TokenizerStep::Token(StreamToken::Eof);
            }

            match self.state {
                TokenizerState::Data => {
                    let Some(c) = self.consume_char() else {
                        self.flush_text();
                        if let Some(tok) = self.pending_tokens.pop_front() {
                            return TokenizerStep::Token(tok);
                        }
                        if self.at_eof() {
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '&' => {
                            self.return_state = TokenizerState::Data;
                            self.state = TokenizerState::CharacterReference;
                        }
                        '<' => {
                            self.flush_text();
                            self.state = TokenizerState::TagOpen;
                        }
                        '\0' => {
                            self.text_buf.push('\0');
                        }
                        other => {
                            self.text_buf.push(other);
                        }
                    }
                }

                TokenizerState::Rcdata => {
                    let Some(c) = self.consume_char() else {
                        self.flush_text();
                        if let Some(tok) = self.pending_tokens.pop_front() {
                            return TokenizerStep::Token(tok);
                        }
                        if self.at_eof() {
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '&' => {
                            self.return_state = TokenizerState::Rcdata;
                            self.state = TokenizerState::CharacterReference;
                        }
                        '<' => {
                            self.state = TokenizerState::RcdataLessThanSign;
                        }
                        '\0' => self.text_buf.push(REPLACEMENT_CHAR),
                        other => self.text_buf.push(other),
                    }
                }

                TokenizerState::Rawtext => {
                    let Some(c) = self.consume_char() else {
                        self.flush_text();
                        if let Some(tok) = self.pending_tokens.pop_front() {
                            return TokenizerStep::Token(tok);
                        }
                        if self.at_eof() {
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '<' => self.state = TokenizerState::RawtextLessThanSign,
                        '\0' => self.text_buf.push(REPLACEMENT_CHAR),
                        other => self.text_buf.push(other),
                    }
                }

                TokenizerState::ScriptData => {
                    let Some(c) = self.consume_char() else {
                        self.flush_text();
                        if let Some(tok) = self.pending_tokens.pop_front() {
                            return TokenizerStep::Token(tok);
                        }
                        if self.at_eof() {
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '<' => self.state = TokenizerState::ScriptDataLessThanSign,
                        '\0' => self.text_buf.push(REPLACEMENT_CHAR),
                        other => self.text_buf.push(other),
                    }
                }

                TokenizerState::Plaintext => {
                    let Some(c) = self.consume_char() else {
                        self.flush_text();
                        if let Some(tok) = self.pending_tokens.pop_front() {
                            return TokenizerStep::Token(tok);
                        }
                        if self.at_eof() {
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c == '\0' {
                        self.text_buf.push(REPLACEMENT_CHAR);
                    } else {
                        self.text_buf.push(c);
                    }
                }

                TokenizerState::TagOpen => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push('<');
                            self.flush_text();
                            self.state = TokenizerState::Data;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '!' => self.state = TokenizerState::MarkupDeclarationOpen,
                        '/' => self.state = TokenizerState::EndTagOpen,
                        c if c.is_ascii_alphabetic() => {
                            self.cur_tag = Some((false, TagData::new("", false)));
                            self.push_back_char(c);
                            self.state = TokenizerState::TagName;
                        }
                        '?' => {
                            self.cur_comment.clear();
                            self.push_back_char(c);
                            self.state = TokenizerState::BogusComment;
                        }
                        other => {
                            self.text_buf.push('<');
                            self.push_back_char(other);
                            self.state = TokenizerState::Data;
                        }
                    }
                }

                TokenizerState::EndTagOpen => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push_str("</");
                            self.flush_text();
                            self.state = TokenizerState::Data;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        c if c.is_ascii_alphabetic() => {
                            self.cur_tag = Some((true, TagData::new("", false)));
                            self.push_back_char(c);
                            self.state = TokenizerState::TagName;
                        }
                        '>' => {
                            self.state = TokenizerState::Data;
                        }
                        other => {
                            self.cur_comment.clear();
                            self.push_back_char(other);
                            self.state = TokenizerState::BogusComment;
                        }
                    }
                }

                TokenizerState::TagName => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_tag = None;
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        c if is_html_ws(c) => self.state = TokenizerState::BeforeAttributeName,
                        '/' => self.state = TokenizerState::SelfClosingStartTag,
                        '>' => {
                            self.state = TokenizerState::Data;
                            self.emit_current_tag();
                        }
                        '\0' => {
                            if let Some((_, ref mut tag)) = self.cur_tag {
                                tag.name.push(REPLACEMENT_CHAR);
                            }
                        }
                        other => {
                            if let Some((_, ref mut tag)) = self.cur_tag {
                                tag.name.push(other.to_ascii_lowercase());
                            }
                        }
                    }
                }

                TokenizerState::RcdataLessThanSign => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push('<');
                            self.state = TokenizerState::Rcdata;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c == '/' {
                        self.temp_buf.clear();
                        self.state = TokenizerState::RcdataEndTagOpen;
                    } else {
                        self.text_buf.push('<');
                        self.push_back_char(c);
                        self.state = TokenizerState::Rcdata;
                    }
                }

                TokenizerState::RcdataEndTagOpen => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push_str("</");
                            self.state = TokenizerState::Rcdata;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c.is_ascii_alphabetic() {
                        self.cur_tag = Some((true, TagData::new("", false)));
                        self.push_back_char(c);
                        self.state = TokenizerState::RcdataEndTagName;
                    } else {
                        self.text_buf.push_str("</");
                        self.push_back_char(c);
                        self.state = TokenizerState::Rcdata;
                    }
                }

                TokenizerState::RcdataEndTagName => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push_str("</");
                            self.text_buf.push_str(&self.temp_buf);
                            self.temp_buf.clear();
                            self.cur_tag = None;
                            self.state = TokenizerState::Rcdata;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if is_html_ws(c) && self.is_appropriate_end_tag() {
                        self.flush_text();
                        self.state = TokenizerState::BeforeAttributeName;
                    } else if c == '/' && self.is_appropriate_end_tag() {
                        self.flush_text();
                        self.state = TokenizerState::SelfClosingStartTag;
                    } else if c == '>' && self.is_appropriate_end_tag() {
                        self.flush_text();
                        self.state = TokenizerState::Data;
                        self.emit_current_tag();
                    } else if c.is_ascii_alphabetic() {
                        if let Some((_, ref mut tag)) = self.cur_tag {
                            tag.name.push(c.to_ascii_lowercase());
                        }
                        self.temp_buf.push(c);
                    } else {
                        self.text_buf.push_str("</");
                        self.text_buf.push_str(&self.temp_buf);
                        self.temp_buf.clear();
                        self.cur_tag = None;
                        self.push_back_char(c);
                        self.state = TokenizerState::Rcdata;
                    }
                }

                TokenizerState::RawtextLessThanSign => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push('<');
                            self.state = TokenizerState::Rawtext;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c == '/' {
                        self.temp_buf.clear();
                        self.state = TokenizerState::RawtextEndTagOpen;
                    } else {
                        self.text_buf.push('<');
                        self.push_back_char(c);
                        self.state = TokenizerState::Rawtext;
                    }
                }

                TokenizerState::RawtextEndTagOpen => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push_str("</");
                            self.state = TokenizerState::Rawtext;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c.is_ascii_alphabetic() {
                        self.cur_tag = Some((true, TagData::new("", false)));
                        self.push_back_char(c);
                        self.state = TokenizerState::RawtextEndTagName;
                    } else {
                        self.text_buf.push_str("</");
                        self.push_back_char(c);
                        self.state = TokenizerState::Rawtext;
                    }
                }

                TokenizerState::RawtextEndTagName => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push_str("</");
                            self.text_buf.push_str(&self.temp_buf);
                            self.temp_buf.clear();
                            self.cur_tag = None;
                            self.state = TokenizerState::Rawtext;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if is_html_ws(c) && self.is_appropriate_end_tag() {
                        self.flush_text();
                        self.state = TokenizerState::BeforeAttributeName;
                    } else if c == '/' && self.is_appropriate_end_tag() {
                        self.flush_text();
                        self.state = TokenizerState::SelfClosingStartTag;
                    } else if c == '>' && self.is_appropriate_end_tag() {
                        self.flush_text();
                        self.state = TokenizerState::Data;
                        self.emit_current_tag();
                    } else if c.is_ascii_alphabetic() {
                        if let Some((_, ref mut tag)) = self.cur_tag {
                            tag.name.push(c.to_ascii_lowercase());
                        }
                        self.temp_buf.push(c);
                    } else {
                        self.text_buf.push_str("</");
                        self.text_buf.push_str(&self.temp_buf);
                        self.temp_buf.clear();
                        self.cur_tag = None;
                        self.push_back_char(c);
                        self.state = TokenizerState::Rawtext;
                    }
                }

                TokenizerState::ScriptDataLessThanSign => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push('<');
                            self.state = TokenizerState::ScriptData;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '/' => {
                            self.temp_buf.clear();
                            self.state = TokenizerState::ScriptDataEndTagOpen;
                        }
                        '!' => {
                            self.text_buf.push_str("<!");
                            self.state = TokenizerState::ScriptDataEscapeStart;
                        }
                        other => {
                            self.text_buf.push('<');
                            self.push_back_char(other);
                            self.state = TokenizerState::ScriptData;
                        }
                    }
                }

                TokenizerState::ScriptDataEndTagOpen => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push_str("</");
                            self.state = TokenizerState::ScriptData;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c.is_ascii_alphabetic() {
                        self.cur_tag = Some((true, TagData::new("", false)));
                        self.push_back_char(c);
                        self.state = TokenizerState::ScriptDataEndTagName;
                    } else {
                        self.text_buf.push_str("</");
                        self.push_back_char(c);
                        self.state = TokenizerState::ScriptData;
                    }
                }

                TokenizerState::ScriptDataEndTagName => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push_str("</");
                            self.text_buf.push_str(&self.temp_buf);
                            self.temp_buf.clear();
                            self.cur_tag = None;
                            self.state = TokenizerState::ScriptData;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if is_html_ws(c) && self.is_appropriate_end_tag() {
                        self.flush_text();
                        self.state = TokenizerState::BeforeAttributeName;
                    } else if c == '/' && self.is_appropriate_end_tag() {
                        self.flush_text();
                        self.state = TokenizerState::SelfClosingStartTag;
                    } else if c == '>' && self.is_appropriate_end_tag() {
                        self.flush_text();
                        self.state = TokenizerState::Data;
                        self.emit_current_tag();
                    } else if c.is_ascii_alphabetic() {
                        if let Some((_, ref mut tag)) = self.cur_tag {
                            tag.name.push(c.to_ascii_lowercase());
                        }
                        self.temp_buf.push(c);
                    } else {
                        self.text_buf.push_str("</");
                        self.text_buf.push_str(&self.temp_buf);
                        self.temp_buf.clear();
                        self.cur_tag = None;
                        self.push_back_char(c);
                        self.state = TokenizerState::ScriptData;
                    }
                }

                TokenizerState::ScriptDataEscapeStart => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.state = TokenizerState::ScriptData;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c == '-' {
                        self.text_buf.push('-');
                        self.state = TokenizerState::ScriptDataEscapeStartDash;
                    } else {
                        self.push_back_char(c);
                        self.state = TokenizerState::ScriptData;
                    }
                }

                TokenizerState::ScriptDataEscapeStartDash => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.state = TokenizerState::ScriptData;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c == '-' {
                        self.text_buf.push('-');
                        self.state = TokenizerState::ScriptDataEscapedDashDash;
                    } else {
                        self.push_back_char(c);
                        self.state = TokenizerState::ScriptData;
                    }
                }

                TokenizerState::ScriptDataEscaped => {
                    let Some(c) = self.consume_char() else {
                        self.flush_text();
                        if let Some(tok) = self.pending_tokens.pop_front() {
                            return TokenizerStep::Token(tok);
                        }
                        if self.at_eof() {
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '-' => {
                            self.text_buf.push('-');
                            self.state = TokenizerState::ScriptDataEscapedDash;
                        }
                        '<' => self.state = TokenizerState::ScriptDataEscapedLessThanSign,
                        '\0' => self.text_buf.push(REPLACEMENT_CHAR),
                        other => self.text_buf.push(other),
                    }
                }

                TokenizerState::ScriptDataEscapedDash => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.state = TokenizerState::ScriptDataEscaped;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '-' => {
                            self.text_buf.push('-');
                            self.state = TokenizerState::ScriptDataEscapedDashDash;
                        }
                        '<' => self.state = TokenizerState::ScriptDataEscapedLessThanSign,
                        '\0' => {
                            self.text_buf.push(REPLACEMENT_CHAR);
                            self.state = TokenizerState::ScriptDataEscaped;
                        }
                        other => {
                            self.text_buf.push(other);
                            self.state = TokenizerState::ScriptDataEscaped;
                        }
                    }
                }

                TokenizerState::ScriptDataEscapedDashDash => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.state = TokenizerState::ScriptDataEscaped;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '-' => self.text_buf.push('-'),
                        '<' => self.state = TokenizerState::ScriptDataEscapedLessThanSign,
                        '>' => {
                            self.text_buf.push('>');
                            self.state = TokenizerState::ScriptData;
                        }
                        '\0' => {
                            self.text_buf.push(REPLACEMENT_CHAR);
                            self.state = TokenizerState::ScriptDataEscaped;
                        }
                        other => {
                            self.text_buf.push(other);
                            self.state = TokenizerState::ScriptDataEscaped;
                        }
                    }
                }

                TokenizerState::ScriptDataEscapedLessThanSign => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push('<');
                            self.state = TokenizerState::ScriptDataEscaped;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c == '/' {
                        self.temp_buf.clear();
                        self.state = TokenizerState::ScriptDataEscapedEndTagOpen;
                    } else {
                        self.text_buf.push('<');
                        self.push_back_char(c);
                        self.state = TokenizerState::ScriptDataEscaped;
                    }
                }

                TokenizerState::ScriptDataEscapedEndTagOpen => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push_str("</");
                            self.state = TokenizerState::ScriptDataEscaped;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c.is_ascii_alphabetic() {
                        self.cur_tag = Some((true, TagData::new("", false)));
                        self.push_back_char(c);
                        self.state = TokenizerState::ScriptDataEscapedEndTagName;
                    } else {
                        self.text_buf.push_str("</");
                        self.push_back_char(c);
                        self.state = TokenizerState::ScriptDataEscaped;
                    }
                }

                TokenizerState::ScriptDataEscapedEndTagName => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push_str("</");
                            self.text_buf.push_str(&self.temp_buf);
                            self.temp_buf.clear();
                            self.cur_tag = None;
                            self.state = TokenizerState::ScriptDataEscaped;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if is_html_ws(c) && self.is_appropriate_end_tag() {
                        self.flush_text();
                        self.state = TokenizerState::BeforeAttributeName;
                    } else if c == '/' && self.is_appropriate_end_tag() {
                        self.flush_text();
                        self.state = TokenizerState::SelfClosingStartTag;
                    } else if c == '>' && self.is_appropriate_end_tag() {
                        self.flush_text();
                        self.state = TokenizerState::Data;
                        self.emit_current_tag();
                    } else if c.is_ascii_alphabetic() {
                        if let Some((_, ref mut tag)) = self.cur_tag {
                            tag.name.push(c.to_ascii_lowercase());
                        }
                        self.temp_buf.push(c);
                    } else {
                        self.text_buf.push_str("</");
                        self.text_buf.push_str(&self.temp_buf);
                        self.temp_buf.clear();
                        self.cur_tag = None;
                        self.push_back_char(c);
                        self.state = TokenizerState::ScriptDataEscaped;
                    }
                }

                TokenizerState::BeforeAttributeName => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_tag = None;
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        c if is_html_ws(c) => {}
                        '/' | '>' => {
                            self.push_back_char(c);
                            self.state = TokenizerState::AfterAttributeName;
                        }
                        '=' => {
                            self.finish_attr();
                            self.has_attr = true;
                            self.cur_attr_name.push('=');
                            self.state = TokenizerState::AttributeName;
                        }
                        other => {
                            self.finish_attr();
                            self.has_attr = true;
                            self.push_back_char(other);
                            self.state = TokenizerState::AttributeName;
                        }
                    }
                }

                TokenizerState::AttributeName => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_tag = None;
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        c if is_html_ws(c) => self.state = TokenizerState::AfterAttributeName,
                        '/' | '>' => {
                            self.push_back_char(c);
                            self.state = TokenizerState::AfterAttributeName;
                        }
                        '=' => self.state = TokenizerState::BeforeAttributeValue,
                        '\0' => self.cur_attr_name.push(REPLACEMENT_CHAR),
                        other => self.cur_attr_name.push(other.to_ascii_lowercase()),
                    }
                }

                TokenizerState::AfterAttributeName => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_tag = None;
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        c if is_html_ws(c) => {}
                        '/' => self.state = TokenizerState::SelfClosingStartTag,
                        '=' => self.state = TokenizerState::BeforeAttributeValue,
                        '>' => {
                            self.state = TokenizerState::Data;
                            self.emit_current_tag();
                        }
                        other => {
                            self.finish_attr();
                            self.has_attr = true;
                            self.push_back_char(other);
                            self.state = TokenizerState::AttributeName;
                        }
                    }
                }

                TokenizerState::BeforeAttributeValue => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_tag = None;
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        c if is_html_ws(c) => {}
                        '"' => self.state = TokenizerState::AttributeValueDoubleQuoted,
                        '\'' => self.state = TokenizerState::AttributeValueSingleQuoted,
                        '>' => {
                            self.state = TokenizerState::Data;
                            self.emit_current_tag();
                        }
                        other => {
                            self.push_back_char(other);
                            self.state = TokenizerState::AttributeValueUnquoted;
                        }
                    }
                }

                TokenizerState::AttributeValueDoubleQuoted => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_tag = None;
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '"' => self.state = TokenizerState::AfterAttributeValueQuoted,
                        '&' => {
                            self.return_state = TokenizerState::AttributeValueDoubleQuoted;
                            self.state = TokenizerState::CharacterReference;
                        }
                        '\0' => self.cur_attr_val.push(REPLACEMENT_CHAR),
                        other => self.cur_attr_val.push(other),
                    }
                }

                TokenizerState::AttributeValueSingleQuoted => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_tag = None;
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '\'' => self.state = TokenizerState::AfterAttributeValueQuoted,
                        '&' => {
                            self.return_state = TokenizerState::AttributeValueSingleQuoted;
                            self.state = TokenizerState::CharacterReference;
                        }
                        '\0' => self.cur_attr_val.push(REPLACEMENT_CHAR),
                        other => self.cur_attr_val.push(other),
                    }
                }

                TokenizerState::AttributeValueUnquoted => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_tag = None;
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        c if is_html_ws(c) => self.state = TokenizerState::BeforeAttributeName,
                        '&' => {
                            self.return_state = TokenizerState::AttributeValueUnquoted;
                            self.state = TokenizerState::CharacterReference;
                        }
                        '>' => {
                            self.state = TokenizerState::Data;
                            self.emit_current_tag();
                        }
                        '\0' => self.cur_attr_val.push(REPLACEMENT_CHAR),
                        other => self.cur_attr_val.push(other),
                    }
                }

                TokenizerState::AfterAttributeValueQuoted => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_tag = None;
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        c if is_html_ws(c) => self.state = TokenizerState::BeforeAttributeName,
                        '/' => self.state = TokenizerState::SelfClosingStartTag,
                        '>' => {
                            self.state = TokenizerState::Data;
                            self.emit_current_tag();
                        }
                        other => {
                            self.push_back_char(other);
                            self.state = TokenizerState::BeforeAttributeName;
                        }
                    }
                }

                TokenizerState::SelfClosingStartTag => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_tag = None;
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c == '>' {
                        if let Some((_, ref mut tag)) = self.cur_tag {
                            tag.self_closing = true;
                        }
                        self.state = TokenizerState::Data;
                        self.emit_current_tag();
                    } else {
                        self.push_back_char(c);
                        self.state = TokenizerState::BeforeAttributeName;
                    }
                }

                TokenizerState::MarkupDeclarationOpen => {
                    match self.starts_with_lookahead("--", false) {
                        None => return TokenizerStep::NeedMoreInput,
                        Some(true) => {
                            self.consume_n(2);
                            self.cur_comment.clear();
                            self.state = TokenizerState::CommentStart;
                            continue;
                        }
                        Some(false) => {}
                    }
                    match self.starts_with_lookahead("doctype", true) {
                        None => return TokenizerStep::NeedMoreInput,
                        Some(true) => {
                            self.consume_n(7);
                            self.state = TokenizerState::Doctype;
                            continue;
                        }
                        Some(false) => {}
                    }
                    match self.starts_with_lookahead("[CDATA[", false) {
                        None => return TokenizerStep::NeedMoreInput,
                        Some(true) => {
                            self.consume_n(7);
                            if self.allow_cdata {
                                self.state = TokenizerState::CdataSection;
                            } else {
                                self.cur_comment = "[CDATA[".to_string();
                                self.state = TokenizerState::BogusComment;
                            }
                            continue;
                        }
                        Some(false) => {}
                    }
                    self.cur_comment.clear();
                    self.state = TokenizerState::BogusComment;
                }

                TokenizerState::BogusComment => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.emit_comment();
                            self.state = TokenizerState::Data;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '>' => {
                            self.state = TokenizerState::Data;
                            self.emit_comment();
                        }
                        '\0' => self.cur_comment.push(REPLACEMENT_CHAR),
                        other => self.cur_comment.push(other),
                    }
                }

                TokenizerState::CommentStart => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.emit_comment();
                            self.state = TokenizerState::Data;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '-' => self.state = TokenizerState::CommentStartDash,
                        '>' => {
                            self.state = TokenizerState::Data;
                            self.emit_comment();
                        }
                        other => {
                            self.push_back_char(other);
                            self.state = TokenizerState::Comment;
                        }
                    }
                }

                TokenizerState::CommentStartDash => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.emit_comment();
                            self.state = TokenizerState::Data;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '-' => self.state = TokenizerState::CommentEnd,
                        '>' => {
                            self.state = TokenizerState::Data;
                            self.emit_comment();
                        }
                        other => {
                            self.cur_comment.push('-');
                            self.push_back_char(other);
                            self.state = TokenizerState::Comment;
                        }
                    }
                }

                TokenizerState::Comment => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.emit_comment();
                            self.state = TokenizerState::Data;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '-' => self.state = TokenizerState::CommentEndDash,
                        '\0' => self.cur_comment.push(REPLACEMENT_CHAR),
                        other => self.cur_comment.push(other),
                    }
                }

                TokenizerState::CommentEndDash => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.emit_comment();
                            self.state = TokenizerState::Data;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c == '-' {
                        self.state = TokenizerState::CommentEnd;
                    } else {
                        self.cur_comment.push('-');
                        self.push_back_char(c);
                        self.state = TokenizerState::Comment;
                    }
                }

                TokenizerState::CommentEnd => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.emit_comment();
                            self.state = TokenizerState::Data;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        '>' => {
                            self.state = TokenizerState::Data;
                            self.emit_comment();
                        }
                        '-' => self.cur_comment.push('-'),
                        other => {
                            self.cur_comment.push_str("--");
                            self.push_back_char(other);
                            self.state = TokenizerState::Comment;
                        }
                    }
                }

                TokenizerState::Doctype => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_doctype = DoctypeData {
                                force_quirks: true,
                                ..DoctypeData::new("")
                            };
                            self.emit_doctype();
                            self.state = TokenizerState::Data;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if is_html_ws(c) {
                        self.state = TokenizerState::BeforeDoctypeName;
                    } else if c == '>' {
                        self.cur_doctype = DoctypeData {
                            force_quirks: true,
                            ..DoctypeData::new("")
                        };
                        self.state = TokenizerState::Data;
                        self.emit_doctype();
                    } else {
                        self.push_back_char(c);
                        self.state = TokenizerState::BeforeDoctypeName;
                    }
                }

                TokenizerState::BeforeDoctypeName => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_doctype = DoctypeData {
                                force_quirks: true,
                                ..DoctypeData::new("")
                            };
                            self.emit_doctype();
                            self.state = TokenizerState::Data;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if is_html_ws(c) {
                        continue;
                    } else if c == '>' {
                        self.cur_doctype = DoctypeData {
                            force_quirks: true,
                            ..DoctypeData::new("")
                        };
                        self.state = TokenizerState::Data;
                        self.emit_doctype();
                    } else {
                        self.cur_doctype = DoctypeData::new(&c.to_ascii_lowercase().to_string());
                        self.state = TokenizerState::DoctypeName;
                    }
                }

                TokenizerState::DoctypeName => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_doctype.force_quirks = true;
                            self.emit_doctype();
                            self.state = TokenizerState::Data;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if is_html_ws(c) {
                        self.state = TokenizerState::AfterDoctypeName;
                    } else if c == '>' {
                        self.state = TokenizerState::Data;
                        self.emit_doctype();
                    } else {
                        self.cur_doctype.name.push(if c == '\0' {
                            REPLACEMENT_CHAR
                        } else {
                            c.to_ascii_lowercase()
                        });
                    }
                }

                TokenizerState::AfterDoctypeName => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.cur_doctype.force_quirks = true;
                            self.emit_doctype();
                            self.state = TokenizerState::Data;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if is_html_ws(c) {
                        continue;
                    } else if c == '>' {
                        self.state = TokenizerState::Data;
                        self.emit_doctype();
                    } else {
                        self.state = TokenizerState::BogusDoctype;
                    }
                }

                TokenizerState::BogusDoctype => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.emit_doctype();
                            self.state = TokenizerState::Data;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c == '>' {
                        self.state = TokenizerState::Data;
                        self.emit_doctype();
                    }
                }

                TokenizerState::CdataSection => {
                    let Some(c) = self.consume_char() else {
                        self.flush_text();
                        if let Some(tok) = self.pending_tokens.pop_front() {
                            return TokenizerStep::Token(tok);
                        }
                        if self.at_eof() {
                            self.eof_emitted = true;
                            return TokenizerStep::Token(StreamToken::Eof);
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c == ']' {
                        self.state = TokenizerState::CdataSectionBracket;
                    } else {
                        self.text_buf.push(c);
                    }
                }

                TokenizerState::CdataSectionBracket => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push(']');
                            self.state = TokenizerState::CdataSection;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    if c == ']' {
                        self.state = TokenizerState::CdataSectionEnd;
                    } else {
                        self.text_buf.push(']');
                        self.push_back_char(c);
                        self.state = TokenizerState::CdataSection;
                    }
                }

                TokenizerState::CdataSectionEnd => {
                    let Some(c) = self.consume_char() else {
                        if self.at_eof() {
                            self.text_buf.push_str("]]");
                            self.state = TokenizerState::CdataSection;
                            continue;
                        }
                        return TokenizerStep::NeedMoreInput;
                    };
                    match c {
                        ']' => self.text_buf.push(']'),
                        '>' => self.state = TokenizerState::Data,
                        other => {
                            self.text_buf.push_str("]]");
                            self.push_back_char(other);
                            self.state = TokenizerState::CdataSection;
                        }
                    }
                }

                TokenizerState::CharacterReference => {
                    if !self.process_character_reference() {
                        return TokenizerStep::NeedMoreInput;
                    }
                }
            }
        }
    }

    /// Resolves a character reference after `&` has been consumed.
    /// Returns `false` if more characters are needed before deciding (chunk boundary).
    fn process_character_reference(&mut self) -> bool {
        // Peek up to 40 chars (longest HTML5 named entity is 32 chars including `;`).
        let mut lookahead = String::new();
        for idx in 0..40 {
            if let Some(c) = self.peek_char(idx) {
                lookahead.push(c);
            } else {
                break;
            }
        }

        if lookahead.is_empty() {
            if !self.eof {
                return false;
            }
            self.append_char_to_return_target('&');
            self.state = self.return_state;
            return true;
        }

        // Numeric character reference: `&#...`
        if lookahead.starts_with('#') {
            if lookahead.len() < 2 && !self.eof {
                return false;
            }
            let bytes = lookahead.as_bytes();
            let is_hex = bytes.len() >= 2 && (bytes[1] == b'x' || bytes[1] == b'X');
            let prefix_len = if is_hex { 2 } else { 1 };
            let mut pos = prefix_len;
            while pos < bytes.len() {
                let b = bytes[pos];
                let ok = if is_hex {
                    b.is_ascii_hexdigit()
                } else {
                    b.is_ascii_digit()
                };
                if !ok {
                    break;
                }
                pos += 1;
            }
            // If we hit the end of buffered input without a terminator and not EOF, wait.
            if pos == bytes.len() && !self.eof && pos < 36 {
                return false;
            }
            if pos == prefix_len {
                // No digits: literal `&`
                self.append_char_to_return_target('&');
                self.state = self.return_state;
                return true;
            }
            let digits = &lookahead[prefix_len..pos];
            let radix = if is_hex { 16 } else { 10 };
            let mut value: u32 = 0;
            for ch in digits.chars() {
                if let Some(d) = ch.to_digit(radix) {
                    value = value.saturating_mul(radix).saturating_add(d);
                    if value > 0x10FFFF {
                        value = 0x110000;
                    }
                }
            }
            let has_semi = pos < bytes.len() && bytes[pos] == b';';
            let consume_count = pos + usize::from(has_semi);
            self.consume_n(consume_count);
            let resolved = numeric_reference_char(value);
            self.append_char_to_return_target(resolved);
            self.state = self.return_state;
            return true;
        }

        // Named character reference: must start with ASCII alphanumeric.
        let first = lookahead.chars().next().unwrap_or(' ');
        if !first.is_ascii_alphanumeric() {
            self.append_char_to_return_target('&');
            self.state = self.return_state;
            return true;
        }

        // Wait if the identifier could still grow across a chunk boundary.
        let mut id_len = 0;
        for c in lookahead.chars() {
            if c.is_ascii_alphanumeric() {
                id_len += 1;
            } else {
                break;
            }
        }
        if id_len == lookahead.len() && !self.eof && lookahead.len() < 34 {
            return false;
        }

        if let Some((matched_len, replacement)) = match_longest_named_str(&lookahead) {
            let matched = &lookahead[..matched_len];
            let in_attr = matches!(
                self.return_state,
                TokenizerState::AttributeValueDoubleQuoted
                    | TokenizerState::AttributeValueSingleQuoted
                    | TokenizerState::AttributeValueUnquoted
            );
            let next_after = lookahead[matched_len..].chars().next();
            let suppress_legacy_attr = in_attr
                && !matched.ends_with(';')
                && next_after.is_some_and(|c| c == '=' || c.is_ascii_alphanumeric());

            if suppress_legacy_attr {
                self.append_char_to_return_target('&');
                self.state = self.return_state;
                return true;
            }

            let char_count = matched.chars().count();
            self.consume_n(char_count);
            for ch in replacement.chars() {
                self.append_char_to_return_target(ch);
            }
            self.state = self.return_state;
            return true;
        }

        self.append_char_to_return_target('&');
        self.state = self.return_state;
        true
    }
}

// ============================================================================
// 4. Incremental DOM Patches, Script Pause/Resume & StreamingHtmlParser
// ============================================================================

/// Incremental DOM mutation emitted during streaming HTML parsing for progressive
/// layout and first-paint before the full document has arrived over the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomPatch {
    /// Document quirks mode determined from DOCTYPE.
    SetQuirksMode(QuirksMode),
    /// A new element node was created in the parser's `DomTree`.
    CreateElement {
        node: NodeId,
        tag_name: String,
        namespace: Namespace,
        attributes: Vec<(String, String)>,
    },
    /// A new text node was created.
    CreateText {
        node: NodeId,
        text: String,
    },
    /// A new comment node was created.
    CreateComment {
        node: NodeId,
        text: String,
    },
    /// `child` was appended as the last child of `parent`.
    AppendChild {
        parent: NodeId,
        child: NodeId,
    },
    /// `child` was inserted before `before` under `parent`.
    InsertBefore {
        parent: NodeId,
        child: NodeId,
        before: NodeId,
    },
    /// An attribute was set or updated on `node`.
    SetAttribute {
        node: NodeId,
        name: String,
        value: String,
    },
    /// Additional text was coalesced onto an existing trailing text node.
    AppendText {
        node: NodeId,
        delta: String,
    },
    /// A `<script>` element finished parsing and is ready for execution or defer queue.
    ScriptReady {
        node: NodeId,
        kind: ScriptKind,
        parser_blocking: bool,
    },
    /// The HTML document reached EOF.
    DocumentEnd,
}

/// Classification of a `<script>` element per HTML Living Standard §4.12.1.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScriptKind {
    Classic,
    Module,
    ImportMap,
    SpeculationRules,
    DataBlock,
}

/// Metadata for a `<script>` element that paused the streaming parser (or was queued).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingScript {
    pub node: NodeId,
    pub kind: ScriptKind,
    pub src: Option<String>,
    pub inline_text: String,
    pub is_async: bool,
    pub is_defer: bool,
    pub nomodule: bool,
    pub integrity: Option<String>,
    pub crossorigin: Option<String>,
    pub referrerpolicy: Option<String>,
    pub parser_blocking: bool,
}

/// Outcome of driving `StreamingHtmlParser::step()` or `push_bytes()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepResult {
    /// Consumed all currently available input; waiting for more bytes or `finish()`.
    NeedMoreInput,
    /// Paused at a parser-blocking `<script>`. Caller should execute it (optionally
    /// invoking `document_write()`) and then call `resume_after_script()`.
    PausedForScript(PendingScript),
    /// Document parsing completed (`StreamToken::Eof` processed).
    Finished,
}

/// Configuration for `StreamingHtmlParser`.
#[derive(Debug, Clone, Copy)]
pub struct StreamingParserOptions {
    /// Scripting flag (`<noscript>` treated as rawtext, parser-blocking scripts pause).
    pub scripting: bool,
    /// Enable speculative `PreloadScanner` running ahead of paused scripts.
    pub enable_preload_scanner: bool,
    /// Emit `DomPatch` records for incremental first-paint.
    pub emit_patches: bool,
    /// Explicit transport charset override (e.g. from HTTP `Content-Type` header).
    pub transport_encoding: Option<TextEncoding>,
    /// Maximum DOM nodes before truncating further element creation.
    pub max_nodes: usize,
    /// Maximum nested `document.write()` recursion depth.
    pub max_document_write_depth: usize,
}

impl Default for StreamingParserOptions {
    fn default() -> Self {
        Self {
            scripting: true,
            enable_preload_scanner: true,
            emit_patches: true,
            transport_encoding: None,
            max_nodes: usize::MAX,
            max_document_write_depth: 32,
        }
    }
}

/// Diagnostic counters for a `StreamingHtmlParser` session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamingParserStats {
    pub bytes_fed: usize,
    pub chars_decoded: usize,
    pub tokens_processed: usize,
    pub patches_emitted: usize,
    pub scripts_paused: usize,
    pub deferred_scripts: usize,
    pub async_scripts: usize,
    pub preload_resources: usize,
    pub document_write_calls: usize,
    pub encoding: TextEncoding,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InsertMode {
    Initial,
    BeforeHtml,
    BeforeHead,
    InHead,
    InHeadNoscript,
    AfterHead,
    InBody,
    Text,
    InTable,
    InCaption,
    InColumnGroup,
    InTableBody,
    InRow,
    InCell,
    InTemplate,
    AfterBody,
    AfterAfterBody,
}

#[derive(Debug, Clone)]
enum FormattingEntry {
    Marker,
    Element(NodeId, TagData),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    Default,
    ListItem,
    Button,
    Table,
}

const STREAM_MAX_DEPTH: usize = 512;

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
    "source", "track", "wbr",
];

const IMPLIED_END_TAGS: &[&str] = &[
    "dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt", "rtc",
];

const FORMATTING_TAGS: &[&str] = &[
    "a", "b", "big", "code", "em", "font", "i", "nobr", "s", "small", "strike", "strong",
    "tt", "u",
];

const HEADING_TAGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];

fn is_void_tag(name: &str) -> bool {
    VOID_ELEMENTS.contains(&name)
}

fn is_special_tag(name: &str) -> bool {
    matches!(
        name,
        "address" | "applet" | "area" | "article" | "aside" | "base" | "basefont"
            | "bgsound" | "blockquote" | "body" | "br" | "button" | "caption" | "center"
            | "col" | "colgroup" | "dd" | "details" | "dir" | "div" | "dl" | "dt" | "embed"
            | "fieldset" | "figcaption" | "figure" | "footer" | "form" | "frame"
            | "frameset" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "head" | "header"
            | "hgroup" | "hr" | "html" | "iframe" | "img" | "input" | "keygen" | "li"
            | "link" | "listing" | "main" | "marquee" | "menu" | "meta" | "nav"
            | "noembed" | "noframes" | "noscript" | "object" | "ol" | "p" | "param"
            | "plaintext" | "pre" | "script" | "search" | "section" | "select" | "source"
            | "style" | "summary" | "table" | "tbody" | "td" | "template" | "textarea"
            | "tfoot" | "th" | "thead" | "title" | "tr" | "track" | "ul" | "wbr" | "xmp"
    )
}

fn classify_script(tag_type: Option<&str>) -> ScriptKind {
    let Some(raw) = tag_type else {
        return ScriptKind::Classic;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ScriptKind::Classic;
    }
    let lower = trimmed.to_ascii_lowercase();
    let essence = lower.split(';').next().unwrap_or("").trim();
    match essence {
        "module" => ScriptKind::Module,
        "importmap" => ScriptKind::ImportMap,
        "speculationrules" => ScriptKind::SpeculationRules,
        "text/javascript"
        | "application/javascript"
        | "application/ecmascript"
        | "application/x-ecmascript"
        | "application/x-javascript"
        | "text/ecmascript"
        | "text/javascript1.0"
        | "text/javascript1.1"
        | "text/javascript1.2"
        | "text/javascript1.3"
        | "text/javascript1.4"
        | "text/javascript1.5"
        | "text/jscript"
        | "text/livescript"
        | "text/x-ecmascript"
        | "text/x-javascript" => ScriptKind::Classic,
        _ => ScriptKind::DataBlock,
    }
}

/// Incremental byte-streaming HTML5 parser with:
/// - split-UTF-8 / UTF-16 / Windows-1252 decoding with BOM & `<meta charset>` sniffing
/// - speculative `PreloadScanner` that continues scanning while paused on blocking scripts
/// - parser-blocking `<script>` pause/resume
/// - re-entrant `document.write()` / `document.writeln()` insertion point
/// - incremental `DomPatch` stream for progressive first-paint
pub struct StreamingHtmlParser {
    options: StreamingParserOptions,
    decoder: IncrementalDecoder,
    tokenizer: StreamingTokenizer,
    preload_scanner: Option<PreloadScanner>,
    tree: DomTree,
    mode: InsertMode,
    original_mode: InsertMode,
    template_modes: Vec<InsertMode>,
    open_elements: Vec<NodeId>,
    active_formatting: Vec<FormattingEntry>,
    head: Option<NodeId>,
    form: Option<NodeId>,
    foster_parenting: bool,
    frameset_ok: bool,
    paused_script: Option<PendingScript>,
    deferred_scripts: Vec<PendingScript>,
    async_scripts: Vec<PendingScript>,
    document_write_depth: usize,
    patches: VecDeque<DomPatch>,
    finished: bool,
    stats: StreamingParserStats,
}

impl Default for StreamingHtmlParser {
    fn default() -> Self {
        Self::new(StreamingParserOptions::default())
    }
}

impl StreamingHtmlParser {
    pub fn new(options: StreamingParserOptions) -> Self {
        let decoder = match options.transport_encoding {
            Some(enc) => IncrementalDecoder::with_transport_encoding(enc),
            None => IncrementalDecoder::new(),
        };
        let preload_scanner = if options.enable_preload_scanner {
            Some(PreloadScanner::new(options.scripting))
        } else {
            None
        };
        Self {
            options,
            decoder,
            tokenizer: StreamingTokenizer::new(),
            preload_scanner,
            tree: DomTree::new(),
            mode: InsertMode::Initial,
            original_mode: InsertMode::Initial,
            template_modes: Vec::new(),
            open_elements: Vec::new(),
            active_formatting: Vec::new(),
            head: None,
            form: None,
            foster_parenting: false,
            frameset_ok: true,
            paused_script: None,
            deferred_scripts: Vec::new(),
            async_scripts: Vec::new(),
            document_write_depth: 0,
            patches: VecDeque::new(),
            finished: false,
            stats: StreamingParserStats::default(),
        }
    }

    /// Reference to the live partially-constructed `DomTree`.
    pub fn dom(&self) -> &DomTree {
        &self.tree
    }

    /// Mutable reference to the live `DomTree`.
    pub fn dom_mut(&mut self) -> &mut DomTree {
        &mut self.tree
    }

    /// Consumes the parser and returns the final `DomTree`.
    pub fn into_dom(self) -> DomTree {
        self.tree
    }

    /// Returns current parser statistics.
    pub fn stats(&self) -> &StreamingParserStats {
        &self.stats
    }

    /// Returns the detected or configured character encoding.
    pub fn encoding(&self) -> TextEncoding {
        self.decoder.encoding()
    }

    /// Returns how the character encoding was determined.
    pub fn charset_source(&self) -> CharsetSource {
        self.decoder.charset_source()
    }

    /// Returns `true` if the parser is currently paused waiting for a script to finish.
    pub fn is_paused_for_script(&self) -> bool {
        self.paused_script.is_some()
    }

    /// Returns the currently paused script, if any.
    pub fn paused_script(&self) -> Option<&PendingScript> {
        self.paused_script.as_ref()
    }

    /// Returns scripts collected with `defer` (or `type="module"` without `async`) to run at EOF.
    pub fn deferred_scripts(&self) -> &[PendingScript] {
        &self.deferred_scripts
    }

    /// Returns scripts collected with `async`.
    pub fn async_scripts(&self) -> &[PendingScript] {
        &self.async_scripts
    }

    /// Drains all emitted `DomPatch` events since the last drain.
    pub fn drain_patches(&mut self) -> Vec<DomPatch> {
        self.patches.drain(..).collect()
    }

    /// Drains all newly discovered speculative preload resources.
    pub fn drain_preload_resources(&mut self) -> Vec<PreloadResource> {
        if let Some(ref mut scanner) = self.preload_scanner {
            let res = scanner.drain_resources();
            self.stats.preload_resources = scanner.total_discovered();
            res
        } else {
            Vec::new()
        }
    }

    /// Feeds a chunk of raw network bytes into the streaming parser and advances parsing
    /// until either input is exhausted, a parser-blocking `<script>` pauses the parser,
    /// or EOF is reached.
    ///
    /// Even if the parser is currently paused on a `<script>`, incoming bytes are still
    /// decoded and fed to the speculative `PreloadScanner` so subresources are discovered
    /// immediately!
    pub fn push_bytes(&mut self, bytes: &[u8]) -> StepResult {
        if self.finished {
            return StepResult::Finished;
        }
        let mut decoded = String::new();
        self.decoder.push_bytes(bytes, &mut decoded);
        self.stats.bytes_fed = self.decoder.total_bytes();
        self.stats.chars_decoded = self.decoder.total_chars();
        self.stats.encoding = self.decoder.encoding();

        if !decoded.is_empty() {
            if let Some(ref mut scanner) = self.preload_scanner {
                scanner.push_str(&decoded);
                self.stats.preload_resources = scanner.total_discovered();
            }
            self.tokenizer.push_str(&decoded);
        }

        self.step()
    }

    /// Convenience helper to feed a UTF-8 `&str` chunk directly.
    pub fn push_str(&mut self, chunk: &str) -> StepResult {
        self.push_bytes(chunk.as_bytes())
    }

    /// Signals EOF on the network byte stream and drives parsing to completion
    /// (unless paused on a parser-blocking `<script>`).
    pub fn finish(&mut self) -> StepResult {
        if self.finished {
            return StepResult::Finished;
        }
        let mut tail = String::new();
        self.decoder.finish(&mut tail);
        self.stats.chars_decoded = self.decoder.total_chars();
        self.stats.encoding = self.decoder.encoding();

        if !tail.is_empty() {
            if let Some(ref mut scanner) = self.preload_scanner {
                scanner.push_str(&tail);
            }
            self.tokenizer.push_str(&tail);
        }
        if let Some(ref mut scanner) = self.preload_scanner {
            scanner.finish();
            self.stats.preload_resources = scanner.total_discovered();
        }
        self.tokenizer.finish();
        self.step()
    }

    /// Re-entrant `document.write(html)` insertion at the active parser insertion point.
    /// Typically called while the parser is paused at a parser-blocking `<script>`.
    /// Returns `Err` if the insertion point is undefined or recursion depth is exceeded.
    pub fn document_write(&mut self, html: &str) -> Result<(), &'static str> {
        if self.finished {
            return Err("document.write() called after document finished parsing");
        }
        if self.document_write_depth >= self.options.max_document_write_depth {
            return Err("document.write() maximum nesting depth exceeded");
        }
        self.document_write_depth += 1;
        self.stats.document_write_calls += 1;
        self.tokenizer.insert_at_insertion_point(html);
        Ok(())
    }

    /// Re-entrant `document.writeln(html)` (appends a newline).
    pub fn document_writeln(&mut self, html: &str) -> Result<(), &'static str> {
        let mut s = String::with_capacity(html.len() + 1);
        s.push_str(html);
        s.push('\n');
        self.document_write(&s)
    }

    /// Resumes parsing after the caller has executed the paused parser-blocking `<script>`.
    /// Any markup injected via `document_write()` is parsed immediately before the rest of
    /// the buffered network stream.
    pub fn resume_after_script(&mut self) -> StepResult {
        self.paused_script = None;
        self.document_write_depth = self.document_write_depth.saturating_sub(1);
        self.step()
    }

    /// Drives the tokenizer and tree builder forward until input is exhausted,
    /// a parser-blocking script pauses execution, or EOF completes.
    pub fn step(&mut self) -> StepResult {
        if self.finished {
            return StepResult::Finished;
        }
        if let Some(ref script) = self.paused_script {
            return StepResult::PausedForScript(script.clone());
        }

        loop {
            let allow_cdata = self
                .current_node()
                .and_then(|id| self.tree.namespace(id))
                .is_some_and(|ns| ns != Namespace::Html);
            self.tokenizer.set_allow_cdata(allow_cdata);

            match self.tokenizer.next_token() {
                TokenizerStep::NeedMoreInput => return StepResult::NeedMoreInput,
                TokenizerStep::Token(tok) => {
                    self.stats.tokens_processed += 1;
                    let is_eof = matches!(tok, StreamToken::Eof);
                    self.process_token(tok);

                    if let Some(ref script) = self.paused_script {
                        return StepResult::PausedForScript(script.clone());
                    }
                    if is_eof {
                        self.finished = true;
                        self.emit_patch(DomPatch::DocumentEnd);
                        return StepResult::Finished;
                    }
                }
            }
        }
    }

    fn emit_patch(&mut self, patch: DomPatch) {
        if self.options.emit_patches {
            self.stats.patches_emitted += 1;
            self.patches.push_back(patch);
        }
    }

    fn current_node(&self) -> Option<NodeId> {
        self.open_elements.last().copied()
    }

    fn tag_of(&self, id: NodeId) -> &str {
        self.tree.tag_name(id).unwrap_or("")
    }

    fn ns_of(&self, id: NodeId) -> Namespace {
        self.tree.namespace(id).unwrap_or(Namespace::Html)
    }

    fn is_html_tag(&self, id: NodeId, name: &str) -> bool {
        self.ns_of(id) == Namespace::Html && self.tag_of(id) == name
    }

    fn has_in_scope(&self, target: &str, scope: ScopeKind) -> bool {
        for &id in self.open_elements.iter().rev() {
            let ns = self.ns_of(id);
            let name = self.tag_of(id);
            if ns == Namespace::Html && name == target {
                return true;
            }
            let is_boundary = match scope {
                ScopeKind::Table => ns == Namespace::Html && matches!(name, "html" | "table" | "template"),
                ScopeKind::Button => {
                    (ns == Namespace::Html && matches!(name, "applet" | "caption" | "html" | "table" | "td" | "th" | "marquee" | "object" | "template" | "button"))
                        || (ns == Namespace::Svg && matches!(name, "foreignobject" | "desc" | "title"))
                        || (ns == Namespace::MathMl && matches!(name, "mi" | "mo" | "mn" | "ms" | "mtext" | "annotation-xml"))
                }
                ScopeKind::ListItem => {
                    (ns == Namespace::Html && matches!(name, "applet" | "caption" | "html" | "table" | "td" | "th" | "marquee" | "object" | "template" | "ol" | "ul"))
                        || (ns == Namespace::Svg && matches!(name, "foreignobject" | "desc" | "title"))
                        || (ns == Namespace::MathMl && matches!(name, "mi" | "mo" | "mn" | "ms" | "mtext" | "annotation-xml"))
                }
                ScopeKind::Default => {
                    (ns == Namespace::Html && matches!(name, "applet" | "caption" | "html" | "table" | "td" | "th" | "marquee" | "object" | "template"))
                        || (ns == Namespace::Svg && matches!(name, "foreignobject" | "desc" | "title"))
                        || (ns == Namespace::MathMl && matches!(name, "mi" | "mo" | "mn" | "ms" | "mtext" | "annotation-xml"))
                }
            };
            if is_boundary {
                return false;
            }
        }
        false
    }

    fn appropriate_insertion_location(&self) -> (NodeId, Option<NodeId>) {
        let target = self.current_node().unwrap_or(self.tree.root_id());
        if self.foster_parenting
            && self.ns_of(target) == Namespace::Html
            && matches!(self.tag_of(target), "table" | "tbody" | "tfoot" | "thead" | "tr")
        {
            let last_template = self
                .open_elements
                .iter()
                .rposition(|&id| self.is_html_tag(id, "template"));
            let last_table = self
                .open_elements
                .iter()
                .rposition(|&id| self.is_html_tag(id, "table"));
            if let Some(ti) = last_template {
                if last_table.is_none_or(|tbl| ti > tbl) {
                    return (self.open_elements[ti], None);
                }
            }
            if let Some(tbl_idx) = last_table {
                let table_id = self.open_elements[tbl_idx];
                if let Some(parent) = self.tree.parent(table_id) {
                    return (parent, Some(table_id));
                }
                if tbl_idx > 0 {
                    return (self.open_elements[tbl_idx - 1], None);
                }
            }
        }
        (target, None)
    }

    fn insert_node_at_loc(&mut self, child: NodeId, parent: NodeId, before: Option<NodeId>) {
        if let Some(ref_node) = before {
            if self.tree.insert_before(parent, child, Some(ref_node)).is_ok() {
                self.emit_patch(DomPatch::InsertBefore {
                    parent,
                    child,
                    before: ref_node,
                });
            }
        } else if self.tree.append_child(parent, child).is_ok() {
            self.emit_patch(DomPatch::AppendChild { parent, child });
        }
    }

    fn create_and_insert_element(&mut self, tag: &TagData, ns: Namespace) -> NodeId {
        if self.tree.node_count() >= self.options.max_nodes {
            self.stats.truncated = true;
            return self.current_node().unwrap_or(self.tree.root_id());
        }
        let (mut parent, before) = self.appropriate_insertion_location();
        if self.open_elements.len() >= STREAM_MAX_DEPTH {
            if let Some(capped) = self.open_elements.get(STREAM_MAX_DEPTH - 1).copied() {
                parent = capped;
            }
        }
        let id = self.tree.create_element_ns(&tag.name, ns);
        for (k, v) in &tag.attributes {
            let _ = self.tree.set_attribute(id, k, v);
        }
        self.emit_patch(DomPatch::CreateElement {
            node: id,
            tag_name: tag.name.clone(),
            namespace: ns,
            attributes: tag.attributes.clone(),
        });
        self.insert_node_at_loc(id, parent, before);
        self.open_elements.push(id);
        id
    }

    fn insert_text(&mut self, text: &str) {
        if text.is_empty() || self.stats.truncated {
            return;
        }
        let (parent, before) = self.appropriate_insertion_location();
        // Coalesce with an adjacent preceding text node if present.
        let prev_text_id = if let Some(ref_id) = before {
            self.tree.get_node(ref_id).and_then(|n| n.prev_sibling)
        } else {
            self.tree.get_node(parent).and_then(|n| n.last_child)
        };
        if let Some(tid) = prev_text_id {
            if let Some(node) = self.tree.get_node_mut(tid) {
                if let NodeData::Text(ref mut existing) = node.data {
                    existing.push_str(text);
                    self.emit_patch(DomPatch::AppendText {
                        node: tid,
                        delta: text.to_string(),
                    });
                    return;
                }
            }
        }
        let tid = self.tree.create_text(text);
        self.emit_patch(DomPatch::CreateText {
            node: tid,
            text: text.to_string(),
        });
        self.insert_node_at_loc(tid, parent, before);
    }

    fn insert_comment(&mut self, text: &str, parent_override: Option<NodeId>) {
        if self.stats.truncated {
            return;
        }
        let (parent, before) = match parent_override {
            Some(p) => (p, None),
            None => self.appropriate_insertion_location(),
        };
        let cid = self.tree.create_comment(text);
        self.emit_patch(DomPatch::CreateComment {
            node: cid,
            text: text.to_string(),
        });
        self.insert_node_at_loc(cid, parent, before);
    }

    fn generate_implied_end_tags(&mut self, except: Option<&str>) {
        while let Some(top) = self.current_node() {
            if self.ns_of(top) == Namespace::Html {
                let name = self.tag_of(top);
                if IMPLIED_END_TAGS.contains(&name) && except != Some(name) {
                    self.open_elements.pop();
                    continue;
                }
            }
            break;
        }
    }

    fn close_p_if_in_button_scope(&mut self) {
        if self.has_in_scope("p", ScopeKind::Button) {
            self.generate_implied_end_tags(Some("p"));
            while let Some(id) = self.open_elements.pop() {
                if self.is_html_tag(id, "p") {
                    break;
                }
            }
        }
    }

    fn push_active_formatting(&mut self, id: NodeId, tag: TagData) {
        // Noah's Ark clause: at most 3 identical formatting elements since last marker.
        let mut matches = Vec::new();
        for (idx, entry) in self.active_formatting.iter().enumerate().rev() {
            match entry {
                FormattingEntry::Marker => break,
                FormattingEntry::Element(_, t) if t.name == tag.name && t.attributes == tag.attributes => {
                    matches.push(idx);
                }
                _ => {}
            }
        }
        if matches.len() >= 3 {
            if let Some(&oldest) = matches.last() {
                self.active_formatting.remove(oldest);
            }
        }
        self.active_formatting.push(FormattingEntry::Element(id, tag));
    }

    fn clear_active_formatting_to_marker(&mut self) {
        while let Some(entry) = self.active_formatting.pop() {
            if matches!(entry, FormattingEntry::Marker) {
                break;
            }
        }
    }

    fn reconstruct_active_formatting(&mut self) {
        let Some(last) = self.active_formatting.last() else {
            return;
        };
        let is_marker_or_open = match last {
            FormattingEntry::Marker => true,
            FormattingEntry::Element(id, _) => self.open_elements.contains(id),
        };
        if is_marker_or_open {
            return;
        }
        let mut idx = self.active_formatting.len() - 1;
        while idx > 0 {
            match &self.active_formatting[idx - 1] {
                FormattingEntry::Marker => break,
                FormattingEntry::Element(id, _) if self.open_elements.contains(id) => break,
                _ => idx -= 1,
            }
        }
        while idx < self.active_formatting.len() {
            if let FormattingEntry::Element(_, tag) = self.active_formatting[idx].clone() {
                let new_id = self.create_and_insert_element(&tag, Namespace::Html);
                self.active_formatting[idx] = FormattingEntry::Element(new_id, tag);
            }
            idx += 1;
        }
    }

    fn reset_insertion_mode(&mut self) {
        for &id in self.open_elements.iter().rev() {
            if self.ns_of(id) != Namespace::Html {
                continue;
            }
            match self.tag_of(id) {
                "td" | "th" => {
                    self.mode = InsertMode::InCell;
                    return;
                }
                "tr" => {
                    self.mode = InsertMode::InRow;
                    return;
                }
                "tbody" | "thead" | "tfoot" => {
                    self.mode = InsertMode::InTableBody;
                    return;
                }
                "caption" => {
                    self.mode = InsertMode::InCaption;
                    return;
                }
                "colgroup" => {
                    self.mode = InsertMode::InColumnGroup;
                    return;
                }
                "table" => {
                    self.mode = InsertMode::InTable;
                    return;
                }
                "template" => {
                    self.mode = self
                        .template_modes
                        .last()
                        .copied()
                        .unwrap_or(InsertMode::InTemplate);
                    return;
                }
                "head" => {
                    self.mode = InsertMode::InHead;
                    return;
                }
                "body" => {
                    self.mode = InsertMode::InBody;
                    return;
                }
                "html" => {
                    self.mode = if self.head.is_none() {
                        InsertMode::BeforeHead
                    } else {
                        InsertMode::AfterHead
                    };
                    return;
                }
                _ => {}
            }
        }
        self.mode = InsertMode::InBody;
    }

    fn enter_raw_text(&mut self, tag: &TagData, state: TokenizerState) {
        self.create_and_insert_element(tag, Namespace::Html);
        self.tokenizer.set_state(state);
        self.original_mode = self.mode;
        self.mode = InsertMode::Text;
    }

    fn finish_script_element(&mut self, script_id: NodeId) {
        let mut inline_text = String::new();
        for child in self.tree.children(script_id) {
            if let Some(node) = self.tree.get_node(child) {
                if let NodeData::Text(ref t) = node.data {
                    inline_text.push_str(t);
                }
            }
        }

        let src = self
            .tree
            .get_attribute(script_id, "src")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let type_attr = self.tree.get_attribute(script_id, "type").map(str::to_string);
        let kind = classify_script(type_attr.as_deref());
        let is_async = self.tree.get_attribute(script_id, "async").is_some();
        let is_defer = self.tree.get_attribute(script_id, "defer").is_some();
        let nomodule = self.tree.get_attribute(script_id, "nomodule").is_some();
        let integrity = self
            .tree
            .get_attribute(script_id, "integrity")
            .map(str::to_string);
        let crossorigin = self
            .tree
            .get_attribute(script_id, "crossorigin")
            .map(str::to_string);
        let referrerpolicy = self
            .tree
            .get_attribute(script_id, "referrerpolicy")
            .map(str::to_string);

        // Per HTML §4.12.1.1:
        // - Data blocks, importmaps, speculationrules, or `nomodule` classic scripts (when
        //   modules are supported) do not block the parser.
        // - Classic scripts without `async` and without (`defer` + `src`) are parser-blocking.
        // - Module scripts are deferred by default unless `async` is set.
        let parser_blocking = self.options.scripting
            && matches!(kind, ScriptKind::Classic)
            && !nomodule
            && !is_async
            && !(is_defer && src.is_some());

        self.emit_patch(DomPatch::ScriptReady {
            node: script_id,
            kind,
            parser_blocking,
        });

        let pending = PendingScript {
            node: script_id,
            kind,
            src,
            inline_text,
            is_async,
            is_defer,
            nomodule,
            integrity,
            crossorigin,
            referrerpolicy,
            parser_blocking,
        };

        if parser_blocking {
            self.stats.scripts_paused += 1;
            self.paused_script = Some(pending);
        } else if self.options.scripting && matches!(kind, ScriptKind::Classic | ScriptKind::Module) && !nomodule {
            if is_async {
                self.stats.async_scripts += 1;
                self.async_scripts.push(pending);
            } else if is_defer || kind == ScriptKind::Module {
                self.stats.deferred_scripts += 1;
                self.deferred_scripts.push(pending);
            }
        }
    }

    fn in_foreign_content(&self, token: &StreamToken) -> bool {
        let Some(cur) = self.current_node() else {
            return false;
        };
        let ns = self.ns_of(cur);
        if ns == Namespace::Html {
            return false;
        }
        let name = self.tag_of(cur);
        // HTML integration points (`svg > foreignObject|desc|title`, `math > annotation-xml`)
        let html_ip = (ns == Namespace::Svg && matches!(name, "foreignobject" | "desc" | "title"))
            || (ns == Namespace::MathMl && name == "annotation-xml");
        if html_ip && matches!(token, StreamToken::StartTag(_) | StreamToken::Text(_)) {
            return false;
        }
        !matches!(token, StreamToken::Eof)
    }

    fn process_token(&mut self, token: StreamToken) {
        if self.in_foreign_content(&token) {
            self.process_foreign(token);
            return;
        }
        match self.mode {
            InsertMode::Initial => self.mode_initial(token),
            InsertMode::BeforeHtml => self.mode_before_html(token),
            InsertMode::BeforeHead => self.mode_before_head(token),
            InsertMode::InHead => self.mode_in_head(token),
            InsertMode::InHeadNoscript => self.mode_in_head_noscript(token),
            InsertMode::AfterHead => self.mode_after_head(token),
            InsertMode::InBody => self.mode_in_body(token),
            InsertMode::Text => self.mode_text(token),
            InsertMode::InTable => self.mode_in_table(token),
            InsertMode::InCaption => self.mode_in_caption(token),
            InsertMode::InColumnGroup => self.mode_in_colgroup(token),
            InsertMode::InTableBody => self.mode_in_table_body(token),
            InsertMode::InRow => self.mode_in_row(token),
            InsertMode::InCell => self.mode_in_cell(token),
            InsertMode::InTemplate => self.mode_in_template(token),
            InsertMode::AfterBody => self.mode_after_body(token),
            InsertMode::AfterAfterBody => self.mode_after_after_body(token),
        }
    }

    fn process_foreign(&mut self, token: StreamToken) {
        match token {
            StreamToken::Text(t) => self.insert_text(&t),
            StreamToken::Comment(c) => self.insert_comment(&c, None),
            StreamToken::StartTag(tag) => {
                let ns = self
                    .current_node()
                    .map(|id| self.ns_of(id))
                    .unwrap_or(Namespace::Svg);
                self.create_and_insert_element(&tag, ns);
                if tag.self_closing {
                    self.open_elements.pop();
                }
            }
            StreamToken::EndTag(tag) => {
                for idx in (0..self.open_elements.len()).rev() {
                    let id = self.open_elements[idx];
                    if self.tag_of(id).eq_ignore_ascii_case(&tag.name) {
                        self.open_elements.truncate(idx);
                        break;
                    }
                    if self.ns_of(id) == Namespace::Html {
                        break;
                    }
                }
            }
            _ => {}
        }
    }

    fn mode_initial(&mut self, token: StreamToken) {
        match token {
            StreamToken::Text(ref t) if t.chars().all(is_html_ws) => {}
            StreamToken::Comment(c) => self.insert_comment(&c, Some(self.tree.root_id())),
            StreamToken::Doctype(dt) => {
                let mode = if dt.force_quirks || dt.name != "html" {
                    QuirksMode::Quirks
                } else {
                    QuirksMode::NoQuirks
                };
                self.tree.set_quirks_mode(mode);
                self.emit_patch(DomPatch::SetQuirksMode(mode));
                self.mode = InsertMode::BeforeHtml;
            }
            other => {
                self.tree.set_quirks_mode(QuirksMode::Quirks);
                self.emit_patch(DomPatch::SetQuirksMode(QuirksMode::Quirks));
                self.mode = InsertMode::BeforeHtml;
                self.process_token(other);
            }
        }
    }

    fn mode_before_html(&mut self, token: StreamToken) {
        match token {
            StreamToken::Doctype(_) => {}
            StreamToken::Comment(c) => self.insert_comment(&c, Some(self.tree.root_id())),
            StreamToken::Text(ref t) if t.chars().all(is_html_ws) => {}
            StreamToken::StartTag(tag) if tag.name == "html" => {
                self.create_and_insert_element(&tag, Namespace::Html);
                self.mode = InsertMode::BeforeHead;
            }
            StreamToken::EndTag(ref tag)
                if !matches!(tag.name.as_str(), "head" | "body" | "html" | "br") => {}
            other => {
                let html_tag = TagData {
                    name: "html".to_string(),
                    ..TagData::new("", false)
                };
                self.create_and_insert_element(&html_tag, Namespace::Html);
                self.mode = InsertMode::BeforeHead;
                self.process_token(other);
            }
        }
    }

    fn mode_before_head(&mut self, token: StreamToken) {
        match token {
            StreamToken::Text(ref t) if t.chars().all(is_html_ws) => {}
            StreamToken::Comment(c) => self.insert_comment(&c, None),
            StreamToken::Doctype(_) => {}
            StreamToken::StartTag(tag) if tag.name == "html" => {
                self.merge_attrs_onto_html(&tag);
            }
            StreamToken::StartTag(tag) if tag.name == "head" => {
                let id = self.create_and_insert_element(&tag, Namespace::Html);
                self.head = Some(id);
                self.mode = InsertMode::InHead;
            }
            StreamToken::EndTag(ref tag)
                if !matches!(tag.name.as_str(), "head" | "body" | "html" | "br") => {}
            other => {
                let head_tag = TagData {
                    name: "head".to_string(),
                    ..TagData::new("", false)
                };
                let id = self.create_and_insert_element(&head_tag, Namespace::Html);
                self.head = Some(id);
                self.mode = InsertMode::InHead;
                self.process_token(other);
            }
        }
    }

    fn mode_in_head(&mut self, token: StreamToken) {
        match token {
            StreamToken::Text(t) => {
                let ws_prefix_len = t
                    .char_indices()
                    .find(|&(_, c)| !is_html_ws(c))
                    .map(|(i, _)| i)
                    .unwrap_or(t.len());
                if ws_prefix_len > 0 {
                    self.insert_text(&t[..ws_prefix_len]);
                }
                if ws_prefix_len < t.len() {
                    let rest = t[ws_prefix_len..].to_string();
                    self.open_elements.pop();
                    self.mode = InsertMode::AfterHead;
                    self.process_token(StreamToken::Text(rest));
                }
            }
            StreamToken::Comment(c) => self.insert_comment(&c, None),
            StreamToken::Doctype(_) => {}
            StreamToken::StartTag(tag) => match tag.name.as_str() {
                "html" => self.merge_attrs_onto_html(&tag),
                "base" | "basefont" | "bgsound" | "link" | "meta" => {
                    self.create_and_insert_element(&tag, Namespace::Html);
                    self.open_elements.pop();
                }
                "title" => self.enter_raw_text(&tag, TokenizerState::Rcdata),
                "noframes" | "style" => self.enter_raw_text(&tag, TokenizerState::Rawtext),
                "noscript" => {
                    if self.options.scripting {
                        self.enter_raw_text(&tag, TokenizerState::Rawtext);
                    } else {
                        self.create_and_insert_element(&tag, Namespace::Html);
                        self.mode = InsertMode::InHeadNoscript;
                    }
                }
                "script" => self.enter_raw_text(&tag, TokenizerState::ScriptData),
                "template" => {
                    self.create_and_insert_element(&tag, Namespace::Html);
                    self.active_formatting.push(FormattingEntry::Marker);
                    self.frameset_ok = false;
                    self.mode = InsertMode::InTemplate;
                    self.template_modes.push(InsertMode::InTemplate);
                }
                "head" => {}
                _ => {
                    self.open_elements.pop();
                    self.mode = InsertMode::AfterHead;
                    self.process_token(StreamToken::StartTag(tag));
                }
            },
            StreamToken::EndTag(tag) => match tag.name.as_str() {
                "head" => {
                    self.open_elements.pop();
                    self.mode = InsertMode::AfterHead;
                }
                "template" => {
                    if self.open_elements.iter().any(|&id| self.is_html_tag(id, "template")) {
                        self.generate_implied_end_tags(None);
                        while let Some(id) = self.open_elements.pop() {
                            if self.is_html_tag(id, "template") {
                                break;
                            }
                        }
                        self.clear_active_formatting_to_marker();
                        self.template_modes.pop();
                        self.reset_insertion_mode();
                    }
                }
                "body" | "html" | "br" => {
                    self.open_elements.pop();
                    self.mode = InsertMode::AfterHead;
                    self.process_token(StreamToken::EndTag(tag));
                }
                _ => {}
            },
            StreamToken::Eof => {
                self.open_elements.pop();
                self.mode = InsertMode::AfterHead;
                self.process_token(StreamToken::Eof);
            }
        }
    }

    fn mode_in_head_noscript(&mut self, token: StreamToken) {
        match token {
            StreamToken::Doctype(_) => {}
            StreamToken::EndTag(ref tag) if tag.name == "noscript" => {
                self.open_elements.pop();
                self.mode = InsertMode::InHead;
            }
            StreamToken::Text(ref t) if t.chars().all(is_html_ws) => self.mode_in_head(token),
            StreamToken::Comment(_) => self.mode_in_head(token),
            StreamToken::StartTag(ref tag)
                if matches!(
                    tag.name.as_str(),
                    "basefont" | "bgsound" | "link" | "meta" | "noframes" | "style"
                ) =>
            {
                self.mode_in_head(token);
            }
            other => {
                self.open_elements.pop();
                self.mode = InsertMode::InHead;
                self.process_token(other);
            }
        }
    }

    fn mode_after_head(&mut self, token: StreamToken) {
        match token {
            StreamToken::Text(t) => {
                let ws_len = t
                    .char_indices()
                    .find(|&(_, c)| !is_html_ws(c))
                    .map(|(i, _)| i)
                    .unwrap_or(t.len());
                if ws_len > 0 {
                    self.insert_text(&t[..ws_len]);
                }
                if ws_len < t.len() {
                    let rest = t[ws_len..].to_string();
                    self.insert_implicit_body();
                    self.process_token(StreamToken::Text(rest));
                }
            }
            StreamToken::Comment(c) => self.insert_comment(&c, None),
            StreamToken::Doctype(_) => {}
            StreamToken::StartTag(tag) if tag.name == "body" => {
                self.create_and_insert_element(&tag, Namespace::Html);
                self.frameset_ok = false;
                self.mode = InsertMode::InBody;
            }
            StreamToken::StartTag(tag)
                if matches!(
                    tag.name.as_str(),
                    "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                        | "style" | "template" | "title"
                ) =>
            {
                if let Some(head_id) = self.head {
                    self.open_elements.push(head_id);
                    self.mode_in_head(StreamToken::StartTag(tag));
                    if let Some(pos) = self.open_elements.iter().rposition(|&id| id == head_id) {
                        self.open_elements.remove(pos);
                    }
                }
            }
            StreamToken::StartTag(tag) if tag.name == "html" => self.merge_attrs_onto_html(&tag),
            other => {
                self.insert_implicit_body();
                self.process_token(other);
            }
        }
    }

    fn insert_implicit_body(&mut self) {
        let body_tag = TagData {
            name: "body".to_string(),
            ..TagData::new("", false)
        };
        self.create_and_insert_element(&body_tag, Namespace::Html);
        self.mode = InsertMode::InBody;
    }

    fn merge_attrs_onto_html(&mut self, tag: &TagData) {
        if let Some(&html_id) = self.open_elements.first() {
            for (k, v) in &tag.attributes {
                if self.tree.get_attribute(html_id, k).is_none() {
                    let _ = self.tree.set_attribute(html_id, k, v);
                    self.emit_patch(DomPatch::SetAttribute {
                        node: html_id,
                        name: k.clone(),
                        value: v.clone(),
                    });
                }
            }
        }
    }

    fn mode_text(&mut self, token: StreamToken) {
        match token {
            StreamToken::Text(t) => self.insert_text(&t),
            StreamToken::EndTag(tag) if tag.name == "script" => {
                let script_id = self.open_elements.pop();
                self.mode = self.original_mode;
                if let Some(id) = script_id {
                    self.finish_script_element(id);
                }
            }
            StreamToken::EndTag(_) => {
                self.open_elements.pop();
                self.mode = self.original_mode;
            }
            StreamToken::Eof => {
                self.open_elements.pop();
                self.mode = self.original_mode;
                self.process_token(StreamToken::Eof);
            }
            _ => {}
        }
    }

    fn mode_in_body(&mut self, token: StreamToken) {
        match token {
            StreamToken::Text(t) => {
                self.reconstruct_active_formatting();
                if !t.chars().all(is_html_ws) {
                    self.frameset_ok = false;
                }
                self.insert_text(&t);
            }
            StreamToken::Comment(c) => self.insert_comment(&c, None),
            StreamToken::Doctype(_) => {}
            StreamToken::Eof => {}
            StreamToken::StartTag(tag) => {
                let name = tag.name.as_str();
                match name {
                    "html" => self.merge_attrs_onto_html(&tag),
                    "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                    | "style" | "template" | "title" => {
                        self.mode_in_head(StreamToken::StartTag(tag));
                    }
                    "body" => {
                        if let Some(&body_id) = self.open_elements.get(1) {
                            if self.is_html_tag(body_id, "body") {
                                self.frameset_ok = false;
                                for (k, v) in &tag.attributes {
                                    if self.tree.get_attribute(body_id, k).is_none() {
                                        let _ = self.tree.set_attribute(body_id, k, v);
                                        self.emit_patch(DomPatch::SetAttribute {
                                            node: body_id,
                                            name: k.clone(),
                                            value: v.clone(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                    "address" | "article" | "aside" | "blockquote" | "center" | "details"
                    | "dialog" | "dir" | "div" | "dl" | "fieldset" | "figcaption" | "figure"
                    | "footer" | "header" | "hgroup" | "main" | "menu" | "nav" | "ol" | "p"
                    | "search" | "section" | "summary" | "ul" => {
                        self.close_p_if_in_button_scope();
                        self.create_and_insert_element(&tag, Namespace::Html);
                    }
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        self.close_p_if_in_button_scope();
                        if let Some(top) = self.current_node() {
                            if self.ns_of(top) == Namespace::Html
                                && HEADING_TAGS.contains(&self.tag_of(top))
                            {
                                self.open_elements.pop();
                            }
                        }
                        self.create_and_insert_element(&tag, Namespace::Html);
                    }
                    "pre" | "listing" => {
                        self.close_p_if_in_button_scope();
                        self.create_and_insert_element(&tag, Namespace::Html);
                        self.frameset_ok = false;
                    }
                    "form" => {
                        if self.form.is_none() {
                            self.close_p_if_in_button_scope();
                            let id = self.create_and_insert_element(&tag, Namespace::Html);
                            self.form = Some(id);
                        }
                    }
                    "li" => {
                        self.frameset_ok = false;
                        for &id in self.open_elements.iter().rev() {
                            if self.is_html_tag(id, "li") {
                                self.generate_implied_end_tags(Some("li"));
                                while let Some(popped) = self.open_elements.pop() {
                                    if self.is_html_tag(popped, "li") {
                                        break;
                                    }
                                }
                                break;
                            }
                            let t = self.tag_of(id);
                            if is_special_tag(t) && !matches!(t, "address" | "div" | "p") {
                                break;
                            }
                        }
                        self.close_p_if_in_button_scope();
                        self.create_and_insert_element(&tag, Namespace::Html);
                    }
                    "dd" | "dt" => {
                        self.frameset_ok = false;
                        for &id in self.open_elements.iter().rev() {
                            if self.is_html_tag(id, "dd") || self.is_html_tag(id, "dt") {
                                let closing = self.tag_of(id).to_string();
                                self.generate_implied_end_tags(Some(&closing));
                                while let Some(popped) = self.open_elements.pop() {
                                    if self.is_html_tag(popped, &closing) {
                                        break;
                                    }
                                }
                                break;
                            }
                            let t = self.tag_of(id);
                            if is_special_tag(t) && !matches!(t, "address" | "div" | "p") {
                                break;
                            }
                        }
                        self.close_p_if_in_button_scope();
                        self.create_and_insert_element(&tag, Namespace::Html);
                    }
                    "plaintext" => {
                        self.close_p_if_in_button_scope();
                        self.create_and_insert_element(&tag, Namespace::Html);
                        self.tokenizer.set_state(TokenizerState::Plaintext);
                    }
                    "button" => {
                        if self.has_in_scope("button", ScopeKind::Default) {
                            self.generate_implied_end_tags(None);
                            while let Some(id) = self.open_elements.pop() {
                                if self.is_html_tag(id, "button") {
                                    break;
                                }
                            }
                        }
                        self.reconstruct_active_formatting();
                        self.create_and_insert_element(&tag, Namespace::Html);
                        self.frameset_ok = false;
                    }
                    t if FORMATTING_TAGS.contains(&t) => {
                        self.reconstruct_active_formatting();
                        let id = self.create_and_insert_element(&tag, Namespace::Html);
                        self.push_active_formatting(id, tag);
                    }
                    "table" => {
                        if self.tree.quirks_mode() != QuirksMode::Quirks {
                            self.close_p_if_in_button_scope();
                        }
                        self.create_and_insert_element(&tag, Namespace::Html);
                        self.frameset_ok = false;
                        self.mode = InsertMode::InTable;
                    }
                    "textarea" => {
                        self.frameset_ok = false;
                        self.enter_raw_text(&tag, TokenizerState::Rcdata);
                    }
                    "xmp" | "iframe" | "noembed" => {
                        self.frameset_ok = false;
                        self.enter_raw_text(&tag, TokenizerState::Rawtext);
                    }
                    "noscript" if self.options.scripting => {
                        self.enter_raw_text(&tag, TokenizerState::Rawtext);
                    }
                    "hr" => {
                        self.close_p_if_in_button_scope();
                        self.create_and_insert_element(&tag, Namespace::Html);
                        self.open_elements.pop();
                        self.frameset_ok = false;
                    }
                    "svg" => {
                        self.reconstruct_active_formatting();
                        self.create_and_insert_element(&tag, Namespace::Svg);
                        if tag.self_closing {
                            self.open_elements.pop();
                        }
                    }
                    "math" => {
                        self.reconstruct_active_formatting();
                        self.create_and_insert_element(&tag, Namespace::MathMl);
                        if tag.self_closing {
                            self.open_elements.pop();
                        }
                    }
                    t if is_void_tag(t) => {
                        self.reconstruct_active_formatting();
                        self.create_and_insert_element(&tag, Namespace::Html);
                        self.open_elements.pop();
                        self.frameset_ok = false;
                    }
                    _ => {
                        self.reconstruct_active_formatting();
                        self.create_and_insert_element(&tag, Namespace::Html);
                    }
                }
            }
            StreamToken::EndTag(tag) => {
                let name = tag.name.as_str();
                match name {
                    "body" => {
                        if self.has_in_scope("body", ScopeKind::Default) {
                            self.mode = InsertMode::AfterBody;
                        }
                    }
                    "html" => {
                        if self.has_in_scope("body", ScopeKind::Default) {
                            self.mode = InsertMode::AfterBody;
                            self.process_token(StreamToken::EndTag(tag));
                        }
                    }
                    "template" => self.mode_in_head(StreamToken::EndTag(tag)),
                    "p" => {
                        if !self.has_in_scope("p", ScopeKind::Button) {
                            let p = TagData {
                                name: "p".to_string(),
                                ..TagData::new("", false)
                            };
                            self.create_and_insert_element(&p, Namespace::Html);
                        }
                        self.close_p_if_in_button_scope();
                    }
                    "li" => {
                        if self.has_in_scope("li", ScopeKind::ListItem) {
                            self.generate_implied_end_tags(Some("li"));
                            while let Some(id) = self.open_elements.pop() {
                                if self.is_html_tag(id, "li") {
                                    break;
                                }
                            }
                        }
                    }
                    "form" => {
                        self.form = None;
                        if self.has_in_scope("form", ScopeKind::Default) {
                            self.generate_implied_end_tags(None);
                            if let Some(pos) = self
                                .open_elements
                                .iter()
                                .rposition(|&id| self.is_html_tag(id, "form"))
                            {
                                self.open_elements.remove(pos);
                            }
                        }
                    }
                    "br" => {
                        self.reconstruct_active_formatting();
                        let br = TagData {
                            name: "br".to_string(),
                            ..TagData::new("", false)
                        };
                        self.create_and_insert_element(&br, Namespace::Html);
                        self.open_elements.pop();
                        self.frameset_ok = false;
                    }
                    t if FORMATTING_TAGS.contains(&t) => {
                        self.close_formatting_element(t);
                    }
                    other => {
                        self.close_any_other_end_tag(other);
                    }
                }
            }
        }
    }

    fn close_formatting_element(&mut self, name: &str) {
        if let Some(pos) = self.active_formatting.iter().rposition(|e| match e {
            FormattingEntry::Element(_, t) => t.name == name,
            FormattingEntry::Marker => false,
        }) {
            if let FormattingEntry::Element(fmt_id, _) = self.active_formatting[pos] {
                self.active_formatting.remove(pos);
                if let Some(oe_pos) = self.open_elements.iter().rposition(|&id| id == fmt_id) {
                    self.open_elements.truncate(oe_pos);
                }
                return;
            }
        }
        self.close_any_other_end_tag(name);
    }

    fn close_any_other_end_tag(&mut self, name: &str) {
        for idx in (0..self.open_elements.len()).rev() {
            let id = self.open_elements[idx];
            if self.is_html_tag(id, name) {
                self.generate_implied_end_tags(Some(name));
                self.open_elements.truncate(idx);
                return;
            }
            if is_special_tag(self.tag_of(id)) {
                return;
            }
        }
    }

    fn clear_stack_back_to(&mut self, tags: &[&str]) {
        while let Some(top) = self.current_node() {
            if self.ns_of(top) == Namespace::Html && tags.contains(&self.tag_of(top)) {
                break;
            }
            self.open_elements.pop();
        }
    }

    fn mode_in_table(&mut self, token: StreamToken) {
        match token {
            StreamToken::Comment(c) => self.insert_comment(&c, None),
            StreamToken::Doctype(_) => {}
            StreamToken::Text(ref t) if t.chars().all(is_html_ws) => self.insert_text(t),
            StreamToken::StartTag(tag) => match tag.name.as_str() {
                "caption" => {
                    self.clear_stack_back_to(&["table", "template", "html"]);
                    self.active_formatting.push(FormattingEntry::Marker);
                    self.create_and_insert_element(&tag, Namespace::Html);
                    self.mode = InsertMode::InCaption;
                }
                "colgroup" => {
                    self.clear_stack_back_to(&["table", "template", "html"]);
                    self.create_and_insert_element(&tag, Namespace::Html);
                    self.mode = InsertMode::InColumnGroup;
                }
                "col" => {
                    self.clear_stack_back_to(&["table", "template", "html"]);
                    let cg = TagData {
                        name: "colgroup".to_string(),
                        ..TagData::new("", false)
                    };
                    self.create_and_insert_element(&cg, Namespace::Html);
                    self.mode = InsertMode::InColumnGroup;
                    self.process_token(StreamToken::StartTag(tag));
                }
                "tbody" | "tfoot" | "thead" => {
                    self.clear_stack_back_to(&["table", "template", "html"]);
                    self.create_and_insert_element(&tag, Namespace::Html);
                    self.mode = InsertMode::InTableBody;
                }
                "td" | "th" | "tr" => {
                    self.clear_stack_back_to(&["table", "template", "html"]);
                    let tb = TagData {
                        name: "tbody".to_string(),
                        ..TagData::new("", false)
                    };
                    self.create_and_insert_element(&tb, Namespace::Html);
                    self.mode = InsertMode::InTableBody;
                    self.process_token(StreamToken::StartTag(tag));
                }
                "style" | "script" | "template" => {
                    self.mode_in_head(StreamToken::StartTag(tag));
                }
                _ => {
                    self.foster_parenting = true;
                    self.mode_in_body(StreamToken::StartTag(tag));
                    self.foster_parenting = false;
                }
            },
            StreamToken::EndTag(tag) => match tag.name.as_str() {
                "table" => {
                    if self.has_in_scope("table", ScopeKind::Table) {
                        while let Some(id) = self.open_elements.pop() {
                            if self.is_html_tag(id, "table") {
                                break;
                            }
                        }
                        self.reset_insertion_mode();
                    }
                }
                "template" => self.mode_in_head(StreamToken::EndTag(tag)),
                _ => {
                    self.foster_parenting = true;
                    self.mode_in_body(StreamToken::EndTag(tag));
                    self.foster_parenting = false;
                }
            },
            other => {
                self.foster_parenting = true;
                self.mode_in_body(other);
                self.foster_parenting = false;
            }
        }
    }

    fn mode_in_caption(&mut self, token: StreamToken) {
        match token {
            StreamToken::EndTag(ref tag) if tag.name == "caption" => {
                if self.has_in_scope("caption", ScopeKind::Table) {
                    self.generate_implied_end_tags(None);
                    while let Some(id) = self.open_elements.pop() {
                        if self.is_html_tag(id, "caption") {
                            break;
                        }
                    }
                    self.clear_active_formatting_to_marker();
                    self.mode = InsertMode::InTable;
                }
            }
            StreamToken::StartTag(ref tag)
                if matches!(
                    tag.name.as_str(),
                    "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr"
                ) =>
            {
                if self.has_in_scope("caption", ScopeKind::Table) {
                    self.generate_implied_end_tags(None);
                    while let Some(id) = self.open_elements.pop() {
                        if self.is_html_tag(id, "caption") {
                            break;
                        }
                    }
                    self.clear_active_formatting_to_marker();
                    self.mode = InsertMode::InTable;
                    self.process_token(token);
                }
            }
            other => self.mode_in_body(other),
        }
    }

    fn mode_in_colgroup(&mut self, token: StreamToken) {
        match token {
            StreamToken::Text(ref t) if t.chars().all(is_html_ws) => self.insert_text(t),
            StreamToken::Comment(c) => self.insert_comment(&c, None),
            StreamToken::StartTag(tag) if tag.name == "col" => {
                self.create_and_insert_element(&tag, Namespace::Html);
                self.open_elements.pop();
            }
            StreamToken::EndTag(ref tag) if tag.name == "colgroup" => {
                if self.current_node().is_some_and(|id| self.is_html_tag(id, "colgroup")) {
                    self.open_elements.pop();
                    self.mode = InsertMode::InTable;
                }
            }
            other => {
                if self.current_node().is_some_and(|id| self.is_html_tag(id, "colgroup")) {
                    self.open_elements.pop();
                    self.mode = InsertMode::InTable;
                    self.process_token(other);
                }
            }
        }
    }

    fn mode_in_table_body(&mut self, token: StreamToken) {
        match token {
            StreamToken::StartTag(tag) if tag.name == "tr" => {
                self.clear_stack_back_to(&["tbody", "tfoot", "thead", "template", "html"]);
                self.create_and_insert_element(&tag, Namespace::Html);
                self.mode = InsertMode::InRow;
            }
            StreamToken::StartTag(tag) if matches!(tag.name.as_str(), "th" | "td") => {
                self.clear_stack_back_to(&["tbody", "tfoot", "thead", "template", "html"]);
                let tr = TagData {
                    name: "tr".to_string(),
                    ..TagData::new("", false)
                };
                self.create_and_insert_element(&tr, Namespace::Html);
                self.mode = InsertMode::InRow;
                self.process_token(StreamToken::StartTag(tag));
            }
            StreamToken::EndTag(tag) if matches!(tag.name.as_str(), "tbody" | "tfoot" | "thead") => {
                if self.has_in_scope(&tag.name, ScopeKind::Table) {
                    self.clear_stack_back_to(&["tbody", "tfoot", "thead", "template", "html"]);
                    self.open_elements.pop();
                    self.mode = InsertMode::InTable;
                }
            }
            StreamToken::EndTag(ref tag) if tag.name == "table" => {
                self.clear_stack_back_to(&["tbody", "tfoot", "thead", "template", "html"]);
                self.open_elements.pop();
                self.mode = InsertMode::InTable;
                self.process_token(token);
            }
            other => self.mode_in_table(other),
        }
    }

    fn mode_in_row(&mut self, token: StreamToken) {
        match token {
            StreamToken::StartTag(tag) if matches!(tag.name.as_str(), "th" | "td") => {
                self.clear_stack_back_to(&["tr", "template", "html"]);
                self.create_and_insert_element(&tag, Namespace::Html);
                self.mode = InsertMode::InCell;
                self.active_formatting.push(FormattingEntry::Marker);
            }
            StreamToken::EndTag(ref tag) if tag.name == "tr" => {
                if self.has_in_scope("tr", ScopeKind::Table) {
                    self.clear_stack_back_to(&["tr", "template", "html"]);
                    self.open_elements.pop();
                    self.mode = InsertMode::InTableBody;
                }
            }
            StreamToken::StartTag(ref tag)
                if matches!(tag.name.as_str(), "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" | "tr") =>
            {
                if self.has_in_scope("tr", ScopeKind::Table) {
                    self.clear_stack_back_to(&["tr", "template", "html"]);
                    self.open_elements.pop();
                    self.mode = InsertMode::InTableBody;
                    self.process_token(token);
                }
            }
            StreamToken::EndTag(ref tag) if matches!(tag.name.as_str(), "table" | "tbody" | "tfoot" | "thead") => {
                if self.has_in_scope("tr", ScopeKind::Table) {
                    self.clear_stack_back_to(&["tr", "template", "html"]);
                    self.open_elements.pop();
                    self.mode = InsertMode::InTableBody;
                    self.process_token(token);
                }
            }
            other => self.mode_in_table(other),
        }
    }

    fn mode_in_cell(&mut self, token: StreamToken) {
        match token {
            StreamToken::EndTag(tag) if matches!(tag.name.as_str(), "td" | "th") => {
                if self.has_in_scope(&tag.name, ScopeKind::Table) {
                    self.generate_implied_end_tags(None);
                    while let Some(id) = self.open_elements.pop() {
                        if self.is_html_tag(id, &tag.name) {
                            break;
                        }
                    }
                    self.clear_active_formatting_to_marker();
                    self.mode = InsertMode::InRow;
                }
            }
            StreamToken::StartTag(ref tag)
                if matches!(
                    tag.name.as_str(),
                    "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr"
                ) =>
            {
                if self.has_in_scope("td", ScopeKind::Table) || self.has_in_scope("th", ScopeKind::Table) {
                    self.generate_implied_end_tags(None);
                    while let Some(id) = self.open_elements.pop() {
                        if self.is_html_tag(id, "td") || self.is_html_tag(id, "th") {
                            break;
                        }
                    }
                    self.clear_active_formatting_to_marker();
                    self.mode = InsertMode::InRow;
                    self.process_token(token);
                }
            }
            StreamToken::EndTag(ref tag)
                if matches!(tag.name.as_str(), "table" | "tbody" | "tfoot" | "thead" | "tr") =>
            {
                if self.has_in_scope(&tag.name, ScopeKind::Table) {
                    self.generate_implied_end_tags(None);
                    while let Some(id) = self.open_elements.pop() {
                        if self.is_html_tag(id, "td") || self.is_html_tag(id, "th") {
                            break;
                        }
                    }
                    self.clear_active_formatting_to_marker();
                    self.mode = InsertMode::InRow;
                    self.process_token(token);
                }
            }
            other => self.mode_in_body(other),
        }
    }

    fn mode_in_template(&mut self, token: StreamToken) {
        match token {
            StreamToken::EndTag(ref tag) if tag.name == "template" => {
                self.mode_in_head(token);
            }
            StreamToken::StartTag(ref tag)
                if matches!(tag.name.as_str(), "caption" | "colgroup" | "tbody" | "tfoot" | "thead") =>
            {
                self.template_modes.pop();
                self.template_modes.push(InsertMode::InTable);
                self.mode = InsertMode::InTable;
                self.process_token(token);
            }
            StreamToken::StartTag(ref tag) if tag.name == "tr" => {
                self.template_modes.pop();
                self.template_modes.push(InsertMode::InTableBody);
                self.mode = InsertMode::InTableBody;
                self.process_token(token);
            }
            StreamToken::StartTag(ref tag) if matches!(tag.name.as_str(), "td" | "th") => {
                self.template_modes.pop();
                self.template_modes.push(InsertMode::InRow);
                self.mode = InsertMode::InRow;
                self.process_token(token);
            }
            StreamToken::StartTag(_) => {
                self.template_modes.pop();
                self.template_modes.push(InsertMode::InBody);
                self.mode = InsertMode::InBody;
                self.process_token(token);
            }
            other => self.mode_in_body(other),
        }
    }

    fn mode_after_body(&mut self, token: StreamToken) {
        match token {
            StreamToken::Text(ref t) if t.chars().all(is_html_ws) => self.mode_in_body(token),
            StreamToken::Comment(c) => {
                let html = self.open_elements.first().copied();
                self.insert_comment(&c, html);
            }
            StreamToken::EndTag(ref tag) if tag.name == "html" => {
                self.mode = InsertMode::AfterAfterBody;
            }
            StreamToken::Eof => {}
            other => {
                self.mode = InsertMode::InBody;
                self.process_token(other);
            }
        }
    }

    fn mode_after_after_body(&mut self, token: StreamToken) {
        match token {
            StreamToken::Comment(c) => self.insert_comment(&c, Some(self.tree.root_id())),
            StreamToken::Text(ref t) if t.chars().all(is_html_ws) => {}
            StreamToken::Eof => {}
            other => {
                self.mode = InsertMode::InBody;
                self.process_token(other);
            }
        }
    }
}

/// Applies a sequence of `DomPatch` events to a shadow/mirror `DomTree` (used by incremental
/// first-paint pipelines to synchronize a compositor-side DOM snapshot from parser patches).
/// Returns a mapping from source `NodeId` to mirror `NodeId`.
pub fn apply_dom_patches(
    mirror: &mut DomTree,
    id_map: &mut std::collections::HashMap<NodeId, NodeId>,
    source_root: NodeId,
    patches: &[DomPatch],
) {
    id_map.entry(source_root).or_insert_with(|| mirror.root_id());
    for patch in patches {
        match patch {
            DomPatch::SetQuirksMode(mode) => mirror.set_quirks_mode(*mode),
            DomPatch::CreateElement {
                node,
                tag_name,
                namespace,
                attributes,
            } => {
                let mid = mirror.create_element_ns(tag_name, *namespace);
                for (k, v) in attributes {
                    let _ = mirror.set_attribute(mid, k, v);
                }
                id_map.insert(*node, mid);
            }
            DomPatch::CreateText { node, text } => {
                let mid = mirror.create_text(text);
                id_map.insert(*node, mid);
            }
            DomPatch::CreateComment { node, text } => {
                let mid = mirror.create_comment(text);
                id_map.insert(*node, mid);
            }
            DomPatch::AppendChild { parent, child } => {
                if let (Some(&mp), Some(&mc)) = (id_map.get(parent), id_map.get(child)) {
                    let _ = mirror.append_child(mp, mc);
                }
            }
            DomPatch::InsertBefore {
                parent,
                child,
                before,
            } => {
                if let (Some(&mp), Some(&mc), Some(&mb)) =
                    (id_map.get(parent), id_map.get(child), id_map.get(before))
                {
                    let _ = mirror.insert_before(mp, mc, Some(mb));
                }
            }
            DomPatch::SetAttribute { node, name, value } => {
                if let Some(&mn) = id_map.get(node) {
                    let _ = mirror.set_attribute(mn, name, value);
                }
            }
            DomPatch::AppendText { node, delta } => {
                if let Some(&mn) = id_map.get(node) {
                    if let Some(n) = mirror.get_node_mut(mn) {
                        if let NodeData::Text(ref mut s) = n.data {
                            s.push_str(delta);
                        }
                    }
                }
            }
            DomPatch::ScriptReady { .. } | DomPatch::DocumentEnd => {}
        }
    }
}
