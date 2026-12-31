//! Sovereign Downloads Manager with Resumable HTTP Range Tracking,
//! RFC 6266 Filename Extraction, EWMA Speed/ETA, SHA-256 Integrity
//! Verification, and CRC-32 Protected Binary Persistence.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use nirvana_url::Url;

use crate::protocol::{BinaryDecoder, BinaryEncoder, Crc32Hasher};

// ============================================================================
// Pure-Rust FIPS 180-4 SHA-256 Incremental Hasher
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

const SHA256_IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// Streaming FIPS 180-4 SHA-256 hasher (zero external dependencies, 100% safe Rust).
#[derive(Debug, Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_bytes: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub const fn new() -> Self {
        Self {
            state: SHA256_IV,
            buffer: [0u8; 64],
            buffer_len: 0,
            total_bytes: 0,
        }
    }

    /// Feeds `data` into the incremental SHA-256 digest state.
    pub fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(data.len() as u64);

        if self.buffer_len > 0 {
            let needed = 64 - self.buffer_len;
            if data.len() < needed {
                self.buffer[self.buffer_len..self.buffer_len + data.len()].copy_from_slice(data);
                self.buffer_len += data.len();
                return;
            }
            self.buffer[self.buffer_len..64].copy_from_slice(&data[..needed]);
            let block = self.buffer;
            self.compress(&block);
            self.buffer_len = 0;
            data = &data[needed..];
        }

        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }

        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    /// Finalizes the digest without consuming `self` (clones internal state).
    pub fn finalize_clone(&self) -> [u8; 32] {
        self.clone().finalize()
    }

    /// Finalizes and returns the 32-byte SHA-256 digest.
    pub fn finalize(mut self) -> [u8; 32] {
        let total_bits = self.total_bytes.wrapping_mul(8);
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;

        if self.buffer_len > 56 {
            for b in &mut self.buffer[self.buffer_len..64] {
                *b = 0;
            }
            let block = self.buffer;
            self.compress(&block);
            self.buffer_len = 0;
        }

        for b in &mut self.buffer[self.buffer_len..56] {
            *b = 0;
        }
        self.buffer[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let final_block = self.buffer;
        self.compress(&final_block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    /// Finalizes and formats the digest as a 64-character lowercase hex string.
    pub fn finalize_hex(self) -> String {
        bytes_to_lower_hex(&self.finalize())
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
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

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;

        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

/// Computes the lowercase hex SHA-256 digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize_hex()
}

/// Constant-time-style case-insensitive comparison of two 64-char hex SHA-256 digests.
pub fn verify_sha256_hex(actual_hex: &str, expected_hex: &str) -> bool {
    let a = actual_hex.trim();
    let b = expected_hex.trim();
    if a.len() != 64 || b.len() != 64 {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
        diff |= x.to_ascii_lowercase() ^ y.to_ascii_lowercase();
    }
    diff == 0
}

fn bytes_to_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

// ============================================================================
// MIME-to-Extension Table & Dangerous Extension Classifier
// ============================================================================

/// Curated MIME-type to canonical file extension mapping (without leading dot).
const MIME_EXTENSION_TABLE: &[(&str, &str)] = &[
    // Documents
    ("application/pdf", "pdf"),
    ("text/plain", "txt"),
    ("text/html", "html"),
    ("text/css", "css"),
    ("text/csv", "csv"),
    ("text/markdown", "md"),
    ("text/xml", "xml"),
    ("application/xml", "xml"),
    ("application/json", "json"),
    ("application/ld+json", "jsonld"),
    ("application/rtf", "rtf"),
    ("application/msword", "doc"),
    (
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "docx",
    ),
    ("application/vnd.ms-excel", "xls"),
    (
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xlsx",
    ),
    ("application/vnd.ms-powerpoint", "ppt"),
    (
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "pptx",
    ),
    ("application/vnd.oasis.opendocument.text", "odt"),
    ("application/vnd.oasis.opendocument.spreadsheet", "ods"),
    ("application/epub+zip", "epub"),
    // Archives & Packages
    ("application/zip", "zip"),
    ("application/x-zip-compressed", "zip"),
    ("application/gzip", "gz"),
    ("application/x-gzip", "gz"),
    ("application/x-tar", "tar"),
    ("application/x-bzip2", "bz2"),
    ("application/x-xz", "xz"),
    ("application/zstd", "zst"),
    ("application/x-7z-compressed", "7z"),
    ("application/vnd.rar", "rar"),
    ("application/x-rar-compressed", "rar"),
    ("application/vnd.android.package-archive", "apk"),
    ("application/x-apple-diskimage", "dmg"),
    ("application/x-msi", "msi"),
    ("application/vnd.debian.binary-package", "deb"),
    ("application/x-rpm", "rpm"),
    ("application/x-iso9660-image", "iso"),
    // Images
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
    ("image/avif", "avif"),
    ("image/svg+xml", "svg"),
    ("image/bmp", "bmp"),
    ("image/x-icon", "ico"),
    ("image/vnd.microsoft.icon", "ico"),
    ("image/tiff", "tiff"),
    ("image/heic", "heic"),
    // Audio
    ("audio/mpeg", "mp3"),
    ("audio/mp4", "m4a"),
    ("audio/ogg", "ogg"),
    ("audio/opus", "opus"),
    ("audio/wav", "wav"),
    ("audio/webm", "weba"),
    ("audio/flac", "flac"),
    ("audio/aac", "aac"),
    // Video
    ("video/mp4", "mp4"),
    ("video/webm", "webm"),
    ("video/ogg", "ogv"),
    ("video/x-matroska", "mkv"),
    ("video/quicktime", "mov"),
    ("video/x-msvideo", "avi"),
    ("video/mpeg", "mpeg"),
    // Fonts
    ("font/woff", "woff"),
    ("font/woff2", "woff2"),
    ("font/ttf", "ttf"),
    ("font/otf", "otf"),
    // Code & WebAssembly
    ("application/javascript", "js"),
    ("text/javascript", "js"),
    ("application/wasm", "wasm"),
    ("application/x-sh", "sh"),
    ("application/x-python-code", "py"),
    ("text/x-rust", "rs"),
    // Binary fallback
    ("application/octet-stream", "bin"),
];

/// Resolves a MIME type (stripping optional `; charset=...` parameters) to a file extension.
pub fn mime_to_extension(mime: &str) -> Option<&'static str> {
    let base = mime.split(';').next()?.trim().to_ascii_lowercase();
    MIME_EXTENSION_TABLE
        .iter()
        .find(|&&(m, _)| m == base)
        .map(|&(_, ext)| ext)
}

/// Reverse lookup from file extension (with or without leading `.`) to MIME type.
pub fn extension_to_mime(ext: &str) -> Option<&'static str> {
    let clean = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    MIME_EXTENSION_TABLE
        .iter()
        .find(|&&(_, e)| e == clean)
        .map(|&(m, _)| m)
}

/// Returns `true` if the filename carries an executable or script extension that
/// should trigger a user confirmation prompt before opening.
pub fn is_potentially_dangerous_filename(filename: &str) -> bool {
    let Some(ext) = filename.rsplit('.').next() else {
        return false;
    };
    if !filename.contains('.') {
        return false;
    }
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "exe"
            | "msi"
            | "msp"
            | "bat"
            | "cmd"
            | "com"
            | "scr"
            | "pif"
            | "ps1"
            | "vbs"
            | "vbe"
            | "jse"
            | "wsf"
            | "wsh"
            | "hta"
            | "jar"
            | "apk"
            | "dmg"
            | "pkg"
            | "appimage"
            | "sh"
            | "bash"
            | "zsh"
            | "dll"
            | "so"
            | "dylib"
            | "reg"
            | "lnk"
    )
}

// ============================================================================
// RFC 6266 Content-Disposition Parser, Path Sanitizer & Deduplicator
// ============================================================================

/// Parsed `Content-Disposition` header result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentDisposition {
    pub disposition_type: String,
    pub filename: Option<String>,
}

/// Parses an HTTP `Content-Disposition` header per RFC 6266 & RFC 5987.
///
/// Prefers `filename*=` (extended UTF-8 / ISO-8859-1 percent-encoded parameter)
/// over plain `filename=`, handles quoted strings with backslash escapes, and
/// strips any embedded directory prefixes.
pub fn parse_content_disposition(header: &str) -> Option<ContentDisposition> {
    let trimmed = header.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts = split_header_params(trimmed);
    let disposition_type = parts.first()?.trim().to_ascii_lowercase();
    if disposition_type.is_empty() {
        return None;
    }

    let mut plain_filename: Option<String> = None;
    let mut ext_filename: Option<String> = None;

    for param in parts.iter().skip(1) {
        let Some((raw_key, raw_val)) = param.split_once('=') else {
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let val = raw_val.trim();

        if key == "filename*" {
            if let Some(decoded) = decode_rfc5987_value(val) {
                ext_filename = Some(decoded);
            }
        } else if key == "filename" {
            let unquoted = unquote_http_param(val);
            if !unquoted.is_empty() {
                plain_filename = Some(unquoted);
            }
        }
    }

    Some(ContentDisposition {
        disposition_type,
        filename: ext_filename.or(plain_filename),
    })
}

fn split_header_params(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut escape = false;

    for ch in input.chars() {
        if escape {
            current.push(ch);
            escape = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            current.push(ch);
            escape = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            current.push(ch);
            continue;
        }
        if ch == ';' && !in_quotes {
            out.push(current.trim().to_string());
            current.clear();
            continue;
        }
        current.push(ch);
    }
    if !current.trim().is_empty() {
        out.push(current.trim().to_string());
    }
    out
}

fn unquote_http_param(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else {
        s.to_string()
    }
}

fn decode_rfc5987_value(raw: &str) -> Option<String> {
    let unquoted = unquote_http_param(raw);
    let first_tick = unquoted.find('\'')?;
    let rest = &unquoted[first_tick + 1..];
    let second_tick = rest.find('\'')?;
    let charset = unquoted[..first_tick].trim().to_ascii_lowercase();
    let encoded = &rest[second_tick + 1..];
    let bytes = percent_decode_bytes(encoded);
    if charset.is_empty() || charset == "utf-8" || charset == "utf8" {
        String::from_utf8(bytes).ok()
    } else if charset == "iso-8859-1" || charset == "latin1" {
        Some(bytes.into_iter().map(|b| b as char).collect())
    } else {
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }
}

fn percent_decode_bytes(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Windows reserved device filenames (case-insensitive, with or without extension).
const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Maximum permitted sanitized filename length in bytes.
pub const MAX_FILENAME_BYTES: usize = 180;

/// Sanitizes an untrusted filename against path traversal (`../`, `..\\`),
/// null/control characters, illegal filesystem characters, trailing dots/spaces,
/// and Windows reserved device names.
pub fn sanitize_filename(raw: &str) -> String {
    // 1. Strip any directory prefix (`/` or `\`) to defeat path traversal.
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw)
        .trim();

    // 2. Replace control chars and illegal filesystem chars with '_'.
    let mut cleaned = String::with_capacity(base.len());
    for ch in base.chars() {
        if ch.is_control()
            || matches!(
                ch,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'
            )
        {
            cleaned.push('_');
        } else if is_invisible_format_char(ch) {
            // Direction overrides and zero-width marks are dropped: with U+202E,
            // `invoice\u{202E}fdp.apk` is listed as `invoiceapk.pdf`.
        } else {
            cleaned.push(ch);
        }
    }

    // 3. Strip leading/trailing dots & whitespace (prevents `.`, `..`, hidden dotfiles, Windows trailing dot issues).
    let trimmed = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let mut result = if trimmed.is_empty() {
        "download".to_string()
    } else {
        trimmed.to_string()
    };

    // 4. Neutralize Windows reserved device stems (e.g., `CON.txt` -> `_CON.txt`).
    let (stem, _ext) = split_filename_stem_ext(&result);
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|&r| r.eq_ignore_ascii_case(stem))
    {
        result.insert(0, '_');
    }

    // 5. Enforce maximum byte length while preserving extension (one that fits; a longer
    // "extension" is only text, and keeping it whole overran the limit).
    if result.len() > MAX_FILENAME_BYTES {
        let (stem, ext) = split_filename_stem_ext(&result);
        let (stem, ext) = if ext.len() > 32 { (result.as_str(), "") } else { (stem, ext) };
        let ext_len = ext.len();
        let max_stem = MAX_FILENAME_BYTES.saturating_sub(ext_len).max(1);
        let mut truncated = String::new();
        for ch in stem.chars() {
            if truncated.len() + ch.len_utf8() > max_stem {
                break;
            }
            truncated.push(ch);
        }
        truncated.push_str(ext);
        result = truncated;
    }

    result
}

/// Bidirectional controls and zero-width characters (Unicode format characters that
/// change how a name reads without showing): U+200B..U+200F, U+202A..U+202E,
/// U+2060..U+2069 and U+FEFF.
fn is_invisible_format_char(ch: char) -> bool {
    matches!(ch, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

/// Splits a filename into `(stem, ext_with_dot)`, preserving common compound
/// archive extensions such as `.tar.gz`, `.tar.bz2`, `.tar.xz`, `.tar.zst`.
pub fn split_filename_stem_ext(filename: &str) -> (&str, &str) {
    const COMPOUND_EXTS: &[&str] = &[".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tar.lz4"];
    let lower = filename.to_ascii_lowercase();
    for &cext in COMPOUND_EXTS {
        if lower.ends_with(cext) && filename.len() > cext.len() {
            let split_at = filename.len() - cext.len();
            return (&filename[..split_at], &filename[split_at..]);
        }
    }
    if let Some(dot) = filename.rfind('.')
        && dot > 0
        && dot + 1 < filename.len()
    {
        return (&filename[..dot], &filename[dot..]);
    }
    (filename, "")
}

/// Resolves the best sanitized filename from `Content-Disposition`, explicit
/// suggestion, URL path basename, and MIME type fallback.
pub fn resolve_download_filename(
    url: &str,
    content_disposition: Option<&str>,
    suggested_filename: Option<&str>,
    mime_type: Option<&str>,
) -> String {
    let candidate = content_disposition
        .and_then(parse_content_disposition)
        .and_then(|cd| cd.filename)
        .or_else(|| {
            suggested_filename
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            Url::parse(url).ok().and_then(|u| {
                let seg = u.path().rsplit('/').next()?.trim();
                if seg.is_empty() {
                    None
                } else {
                    let decoded = percent_decode_bytes(seg);
                    Some(String::from_utf8_lossy(&decoded).into_owned())
                }
            })
        })
        .unwrap_or_else(|| "download".to_string());

    let mut sanitized = sanitize_filename(&candidate);
    let (_stem, ext) = split_filename_stem_ext(&sanitized);
    if ext.is_empty()
        && let Some(mime) = mime_type
        && let Some(inferred_ext) = mime_to_extension(mime)
    {
        sanitized.push('.');
        sanitized.push_str(inferred_ext);
    }
    sanitized
}

/// Deduplicates `filename` against `existing_names` (case-insensitive) by
/// appending ` (1)`, ` (2)`, ... before the extension (e.g. `report (1).pdf`).
pub fn deduplicate_filename(filename: &str, existing_names: &BTreeSet<String>) -> String {
    let lower_set: BTreeSet<String> = existing_names
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if !lower_set.contains(&filename.to_ascii_lowercase()) {
        return filename.to_string();
    }
    let (stem, ext) = split_filename_stem_ext(filename);
    let mut counter = 1u32;
    loop {
        let candidate = format!("{} ({}){}", stem, counter, ext);
        if !lower_set.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
        counter = counter.saturating_add(1);
    }
}

// ============================================================================
// HTTP Range Resume Tracking & Content-Range Parser
// ============================================================================

/// Parsed HTTP `Content-Range` header (`bytes start-end/total` or `bytes start-end/*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentRangeInfo {
    pub start: u64,
    pub end: u64,
    pub total: Option<u64>,
}

/// Parses an HTTP `Content-Range` response header value.
pub fn parse_content_range(header: &str) -> Option<ContentRangeInfo> {
    let trimmed = header.trim();
    let rest = trimmed
        .strip_prefix("bytes ")
        .or_else(|| trimmed.strip_prefix("BYTES "))?
        .trim();
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_s, end_s) = range_part.split_once('-')?;
    let start = start_s.trim().parse::<u64>().ok()?;
    let end = end_s.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    if let Some(t) = total
        && end >= t
    {
        return None;
    }
    Some(ContentRangeInfo { start, end, total })
}

/// HTTP `Range: bytes=N-` resumability state for a download.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RangeResumeState {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub accept_ranges: bool,
    pub bytes_received: u64,
    pub total_bytes: Option<u64>,
}

/// Action to take after inspecting the server's HTTP response to a resume request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeResponseAction {
    /// Server honored `206 Partial Content`; continue appending at `offset`.
    AppendFromOffset(u64),
    /// Server returned `200 OK` (ignored Range or validator changed); restart from byte 0.
    RestartFromZero,
    /// Server returned `416 Range Not Satisfiable`; abort or reset.
    RangeNotSatisfiable,
}

impl RangeResumeState {
    /// Returns `true` if this download has partial data and can request `Range: bytes=N-`.
    pub fn can_resume(&self) -> bool {
        self.accept_ranges && self.bytes_received > 0
    }

    /// Generates the HTTP request headers (`Range` and optional `If-Range`) needed
    /// to resume from `bytes_received`.
    pub fn build_resume_headers(&self) -> Vec<(String, String)> {
        if !self.can_resume() {
            return Vec::new();
        }
        let mut headers = vec![(
            "Range".to_string(),
            format!("bytes={}-", self.bytes_received),
        )];
        if let Some(ref etag) = self.etag {
            headers.push(("If-Range".to_string(), etag.clone()));
        } else if let Some(ref lm) = self.last_modified {
            headers.push(("If-Range".to_string(), lm.clone()));
        }
        headers
    }

    /// Validates a server response status and optional `Content-Range` header
    /// when resuming a paused download.
    pub fn evaluate_resume_response(
        &mut self,
        status_code: u16,
        content_range: Option<&str>,
    ) -> ResumeResponseAction {
        match status_code {
            206 => {
                if let Some(cr) = content_range.and_then(parse_content_range)
                    && cr.start == self.bytes_received
                {
                    if let Some(total) = cr.total {
                        self.total_bytes = Some(total);
                    }
                    return ResumeResponseAction::AppendFromOffset(cr.start);
                }
                self.bytes_received = 0;
                ResumeResponseAction::RestartFromZero
            }
            200 => {
                self.bytes_received = 0;
                ResumeResponseAction::RestartFromZero
            }
            416 => ResumeResponseAction::RangeNotSatisfiable,
            _ => ResumeResponseAction::RestartFromZero,
        }
    }

    /// Returns completion progress in `[0.0, 100.0]`, or `None` if `total_bytes` is unknown.
    pub fn progress_percent(&self) -> Option<f64> {
        let total = self.total_bytes?;
        if total == 0 {
            return Some(100.0);
        }
        Some(((self.bytes_received as f64) / (total as f64) * 100.0).clamp(0.0, 100.0))
    }
}

// ============================================================================
// EWMA Download Speed & ETA Estimator
// ============================================================================

/// Exponentially Weighted Moving Average (EWMA) throughput & ETA estimator.
#[derive(Debug, Clone)]
pub struct SpeedEstimator {
    alpha: f64,
    ewma_bps: f64,
    instant_bps: f64,
    last_sample_ms: Option<u64>,
    sample_count: u64,
    recent_window: VecDeque<(u64, u64)>,
}

impl Default for SpeedEstimator {
    fn default() -> Self {
        Self::new(0.25)
    }
}

impl SpeedEstimator {
    pub fn new(alpha: f64) -> Self {
        Self {
            alpha: alpha.clamp(0.05, 0.95),
            ewma_bps: 0.0,
            instant_bps: 0.0,
            last_sample_ms: None,
            sample_count: 0,
            recent_window: VecDeque::with_capacity(16),
        }
    }

    /// Records `delta_bytes` received at timestamp `now_ms`.
    pub fn record_bytes(&mut self, delta_bytes: u64, now_ms: u64) {
        if let Some(prev_ms) = self.last_sample_ms {
            let dt_ms = now_ms.saturating_sub(prev_ms);
            if dt_ms > 0 {
                let bps = (delta_bytes as f64) * 1000.0 / (dt_ms as f64);
                self.instant_bps = bps;
                if self.sample_count == 0 {
                    self.ewma_bps = bps;
                } else {
                    self.ewma_bps = self.alpha * bps + (1.0 - self.alpha) * self.ewma_bps;
                }
                self.sample_count += 1;
            }
        }
        self.last_sample_ms = Some(now_ms);
        if self.recent_window.len() >= 16 {
            self.recent_window.pop_front();
        }
        self.recent_window.push_back((now_ms, delta_bytes));
    }

    /// Resets timing anchors (e.g. when resuming after a pause so idle time does not skew speed).
    pub fn reset_after_pause(&mut self, now_ms: u64) {
        self.last_sample_ms = Some(now_ms);
        self.instant_bps = 0.0;
        self.recent_window.clear();
    }

    /// Smoothed throughput in bytes per second.
    pub fn bytes_per_second(&self) -> f64 {
        self.ewma_bps
    }

    /// Most recent instantaneous throughput sample in bytes per second.
    pub fn instant_bytes_per_second(&self) -> f64 {
        self.instant_bps
    }

    /// Estimated remaining time in seconds given `bytes_received` and `total_bytes`.
    pub fn eta_seconds(&self, bytes_received: u64, total_bytes: Option<u64>) -> Option<f64> {
        let total = total_bytes?;
        if bytes_received >= total {
            return Some(0.0);
        }
        if self.ewma_bps <= 1.0 {
            return None;
        }
        let remaining = (total - bytes_received) as f64;
        Some(remaining / self.ewma_bps)
    }
}

// ============================================================================
// Download State, Errors & Item Model
// ============================================================================

/// Unique download identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct DownloadId(pub u64);

impl fmt::Display for DownloadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Download({})", self.0)
    }
}

/// Failure reasons for a download or persistence operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    NotFound(DownloadId),
    InvalidTransition {
        id: DownloadId,
        action: &'static str,
    },
    NetworkError(String),
    IntegrityMismatch {
        expected: String,
        actual: String,
    },
    RangeNotSatisfiable,
    PersistenceCorrupt(String),
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "download {} not found", id),
            Self::InvalidTransition { id, action } => {
                write!(f, "cannot {} download {} in its current state", action, id)
            }
            Self::NetworkError(msg) => write!(f, "download network error: {}", msg),
            Self::IntegrityMismatch { expected, actual } => write!(
                f,
                "SHA-256 mismatch: expected {}, got {}",
                expected, actual
            ),
            Self::RangeNotSatisfiable => write!(f, "HTTP 416 Range Not Satisfiable"),
            Self::PersistenceCorrupt(msg) => write!(f, "download persistence corrupt: {}", msg),
        }
    }
}

impl std::error::Error for DownloadError {}

/// Lifecycle state of a single [`DownloadItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadState {
    Queued,
    InProgress,
    Paused,
    Completed,
    Failed(String),
    Cancelled,
}

impl DownloadState {
    fn tag(&self) -> u8 {
        match self {
            Self::Queued => 0,
            Self::InProgress => 1,
            Self::Paused => 2,
            Self::Completed => 3,
            Self::Failed(_) => 4,
            Self::Cancelled => 5,
        }
    }
}

/// Request parameters for enqueuing a new download.
#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub url: String,
    pub referrer: Option<String>,
    pub save_dir: String,
    pub suggested_filename: Option<String>,
    pub content_disposition: Option<String>,
    pub mime_type: Option<String>,
    pub total_bytes: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub accept_ranges: bool,
    pub expected_sha256: Option<String>,
}

/// Full state record for an individual download.
#[derive(Debug, Clone)]
pub struct DownloadItem {
    pub id: DownloadId,
    pub url: String,
    pub referrer: Option<String>,
    pub save_dir: String,
    pub filename: String,
    pub final_path: String,
    pub mime_type: Option<String>,
    pub state: DownloadState,
    pub resume: RangeResumeState,
    pub speed: SpeedEstimator,
    pub expected_sha256: Option<String>,
    pub computed_sha256: Option<String>,
    pub is_dangerous_type: bool,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub completed_at_ms: Option<u64>,
    pub retry_count: u32,
    hasher: Sha256,
}

impl DownloadItem {
    pub fn progress_percent(&self) -> Option<f64> {
        self.resume.progress_percent()
    }

    pub fn speed_bps(&self) -> f64 {
        if self.state == DownloadState::InProgress {
            self.speed.bytes_per_second()
        } else {
            0.0
        }
    }

    pub fn eta_seconds(&self) -> Option<f64> {
        if self.state != DownloadState::InProgress {
            return None;
        }
        self.speed
            .eta_seconds(self.resume.bytes_received, self.resume.total_bytes)
    }

    /// Returns the HTTP `Range` / `If-Range` headers to resume this download.
    pub fn resume_headers(&self) -> Vec<(String, String)> {
        self.resume.build_resume_headers()
    }
}

// ============================================================================
// DownloadManager & Binary Persistence (`NDLM` v1)
// ============================================================================

const PERSIST_MAGIC: [u8; 4] = *b"NDLM";
const PERSIST_VERSION: u16 = 1;

/// Sovereign multi-download queue manager with concurrency limiting,
/// resumable Range support, streaming SHA-256 verification, and binary persistence.
#[derive(Debug)]
pub struct DownloadManager {
    max_concurrent: usize,
    next_id: u64,
    items: BTreeMap<DownloadId, DownloadItem>,
    queue_order: VecDeque<DownloadId>,
    occupied_paths: BTreeSet<String>,
}

impl Default for DownloadManager {
    fn default() -> Self {
        Self::new(4)
    }
}

impl DownloadManager {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            max_concurrent: max_concurrent.max(1),
            next_id: 1,
            items: BTreeMap::new(),
            queue_order: VecDeque::new(),
            occupied_paths: BTreeSet::new(),
        }
    }

    /// Enqueues a new download, resolving and sanitizing its filename,
    /// deduplicating collisions in `save_dir`, and automatically promoting it
    /// to `InProgress` if a concurrency slot is available.
    pub fn enqueue(&mut self, req: DownloadRequest, now_ms: u64) -> DownloadId {
        let id = DownloadId(self.next_id);
        self.next_id += 1;

        let base_name = resolve_download_filename(
            &req.url,
            req.content_disposition.as_deref(),
            req.suggested_filename.as_deref(),
            req.mime_type.as_deref(),
        );

        let save_dir_norm = req.save_dir.trim_end_matches(['/', '\\']).to_string();
        let existing_in_dir: BTreeSet<String> = self
            .items
            .values()
            .filter(|it| it.save_dir == save_dir_norm)
            .map(|it| it.filename.clone())
            .chain(self.occupied_paths.iter().cloned())
            .collect();

        let filename = deduplicate_filename(&base_name, &existing_in_dir);
        let final_path = if save_dir_norm.is_empty() {
            filename.clone()
        } else {
            format!("{}/{}", save_dir_norm, filename)
        };
        let is_dangerous_type = is_potentially_dangerous_filename(&filename);

        let mut speed = SpeedEstimator::default();
        speed.reset_after_pause(now_ms);

        let item = DownloadItem {
            id,
            url: req.url,
            referrer: req.referrer,
            save_dir: save_dir_norm,
            filename,
            final_path,
            mime_type: req.mime_type,
            state: DownloadState::Queued,
            resume: RangeResumeState {
                etag: req.etag,
                last_modified: req.last_modified,
                accept_ranges: req.accept_ranges,
                bytes_received: 0,
                total_bytes: req.total_bytes,
            },
            speed,
            expected_sha256: req.expected_sha256,
            computed_sha256: None,
            is_dangerous_type,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            completed_at_ms: None,
            retry_count: 0,
            hasher: Sha256::new(),
        };

        self.items.insert(id, item);
        self.queue_order.push_back(id);
        self.promote_queued(now_ms);
        id
    }

    /// Registers an existing filename on disk so collision deduplication avoids overwriting it.
    pub fn register_existing_filename(&mut self, filename: impl Into<String>) {
        self.occupied_paths.insert(filename.into());
    }

    /// Feeds a received data chunk into an active download, updating byte counts,
    /// streaming SHA-256 digest, and EWMA throughput/ETA.
    pub fn receive_chunk(
        &mut self,
        id: DownloadId,
        chunk: &[u8],
        now_ms: u64,
    ) -> Result<u64, DownloadError> {
        let item = self.items.get_mut(&id).ok_or(DownloadError::NotFound(id))?;
        if item.state != DownloadState::InProgress {
            return Err(DownloadError::InvalidTransition {
                id,
                action: "receive_chunk",
            });
        }
        item.hasher.update(chunk);
        item.resume.bytes_received = item.resume.bytes_received.saturating_add(chunk.len() as u64);
        item.speed.record_bytes(chunk.len() as u64, now_ms);
        item.updated_at_ms = now_ms;
        Ok(item.resume.bytes_received)
    }

    /// Pauses an `InProgress` or `Queued` download and promotes the next queued item.
    pub fn pause(&mut self, id: DownloadId, now_ms: u64) -> Result<(), DownloadError> {
        let item = self.items.get_mut(&id).ok_or(DownloadError::NotFound(id))?;
        match item.state {
            DownloadState::InProgress | DownloadState::Queued => {
                item.state = DownloadState::Paused;
                item.updated_at_ms = now_ms;
            }
            _ => {
                return Err(DownloadError::InvalidTransition { id, action: "pause" });
            }
        }
        self.promote_queued(now_ms);
        Ok(())
    }

    /// Resumes a `Paused` or `Failed` download, returning the HTTP `Range` headers
    /// to send on the resumed request.
    pub fn resume(
        &mut self,
        id: DownloadId,
        now_ms: u64,
    ) -> Result<Vec<(String, String)>, DownloadError> {
        let headers = {
            let item = self.items.get_mut(&id).ok_or(DownloadError::NotFound(id))?;
            match item.state {
                DownloadState::Paused | DownloadState::Failed(_) => {
                    if matches!(item.state, DownloadState::Failed(_)) {
                        item.retry_count = item.retry_count.saturating_add(1);
                    }
                    item.state = DownloadState::Queued;
                    item.speed.reset_after_pause(now_ms);
                    item.updated_at_ms = now_ms;
                    item.resume.build_resume_headers()
                }
                _ => {
                    return Err(DownloadError::InvalidTransition {
                        id,
                        action: "resume",
                    });
                }
            }
        };
        if !self.queue_order.contains(&id) {
            self.queue_order.push_back(id);
        }
        self.promote_queued(now_ms);
        Ok(headers)
    }

    /// Applies the server's HTTP response to a resumed download (`206`, `200`, or `416`),
    /// resetting the streaming SHA-256 hasher if the server falls back to `200 OK`.
    pub fn apply_resume_response(
        &mut self,
        id: DownloadId,
        status_code: u16,
        content_range: Option<&str>,
        now_ms: u64,
    ) -> Result<ResumeResponseAction, DownloadError> {
        let item = self.items.get_mut(&id).ok_or(DownloadError::NotFound(id))?;
        let action = item
            .resume
            .evaluate_resume_response(status_code, content_range);
        match action {
            ResumeResponseAction::AppendFromOffset(_) => {}
            ResumeResponseAction::RestartFromZero => {
                item.hasher = Sha256::new();
            }
            ResumeResponseAction::RangeNotSatisfiable => {
                item.state = DownloadState::Failed("HTTP 416 Range Not Satisfiable".to_string());
                item.updated_at_ms = now_ms;
                self.promote_queued(now_ms);
                return Err(DownloadError::RangeNotSatisfiable);
            }
        }
        item.updated_at_ms = now_ms;
        Ok(action)
    }

    /// Marks an `InProgress` download complete, computing its final SHA-256 digest
    /// and verifying it against `expected_sha256` if provided.
    pub fn complete(&mut self, id: DownloadId, now_ms: u64) -> Result<String, DownloadError> {
        let result = {
            let item = self.items.get_mut(&id).ok_or(DownloadError::NotFound(id))?;
            if item.state != DownloadState::InProgress {
                return Err(DownloadError::InvalidTransition {
                    id,
                    action: "complete",
                });
            }
            let digest_hex = bytes_to_lower_hex(&item.hasher.finalize_clone());
            item.computed_sha256 = Some(digest_hex.clone());
            item.updated_at_ms = now_ms;

            if let Some(ref expected) = item.expected_sha256
                && !verify_sha256_hex(&digest_hex, expected)
            {
                item.state = DownloadState::Failed(format!(
                    "SHA-256 integrity mismatch (expected {}, got {})",
                    expected, digest_hex
                ));
                Err(DownloadError::IntegrityMismatch {
                    expected: expected.clone(),
                    actual: digest_hex,
                })
            } else {
                item.resume.total_bytes = Some(item.resume.bytes_received);
                item.state = DownloadState::Completed;
                item.completed_at_ms = Some(now_ms);
                Ok(digest_hex)
            }
        };
        self.promote_queued(now_ms);
        result
    }

    /// Marks a download as `Failed` with an error reason and promotes queued work.
    pub fn fail(&mut self, id: DownloadId, reason: impl Into<String>, now_ms: u64) -> Result<(), DownloadError> {
        let item = self.items.get_mut(&id).ok_or(DownloadError::NotFound(id))?;
        item.state = DownloadState::Failed(reason.into());
        item.updated_at_ms = now_ms;
        self.promote_queued(now_ms);
        Ok(())
    }

    /// Cancels a download and frees its concurrency slot.
    pub fn cancel(&mut self, id: DownloadId, now_ms: u64) -> Result<(), DownloadError> {
        let item = self.items.get_mut(&id).ok_or(DownloadError::NotFound(id))?;
        if matches!(item.state, DownloadState::Completed | DownloadState::Cancelled) {
            return Err(DownloadError::InvalidTransition {
                id,
                action: "cancel",
            });
        }
        item.state = DownloadState::Cancelled;
        item.updated_at_ms = now_ms;
        self.promote_queued(now_ms);
        Ok(())
    }

    /// Removes a completed, failed, or cancelled download from the history list.
    pub fn remove(&mut self, id: DownloadId) -> Result<DownloadItem, DownloadError> {
        self.items.remove(&id).ok_or(DownloadError::NotFound(id))
    }

    pub fn get(&self, id: DownloadId) -> Option<&DownloadItem> {
        self.items.get(&id)
    }

    pub fn list_all(&self) -> Vec<&DownloadItem> {
        self.items.values().collect()
    }

    pub fn active_count(&self) -> usize {
        self.items
            .values()
            .filter(|it| it.state == DownloadState::InProgress)
            .count()
    }

    pub fn aggregate_speed_bps(&self) -> f64 {
        self.items.values().map(|it| it.speed_bps()).sum()
    }

    fn promote_queued(&mut self, now_ms: u64) {
        while self.active_count() < self.max_concurrent {
            let Some(next_id) = self.queue_order.pop_front() else {
                break;
            };
            if let Some(item) = self.items.get_mut(&next_id)
                && item.state == DownloadState::Queued
            {
                item.state = DownloadState::InProgress;
                item.updated_at_ms = now_ms;
                item.speed.reset_after_pause(now_ms);
            }
        }
    }

    // ------------------------------------------------------------------------
    // Binary Persistence (`NDLM` v1 + CRC-32)
    // ------------------------------------------------------------------------

    /// Serializes the entire download manager state into a CRC-32 protected
    /// binary blob suitable for atomic disk persistence.
    pub fn serialize_binary(&self) -> Vec<u8> {
        let mut enc = BinaryEncoder::with_capacity(512);
        enc.write_u64(self.max_concurrent as u64);
        enc.write_u64(self.next_id);
        enc.write_u32(self.items.len() as u32);

        for item in self.items.values() {
            enc.write_u64(item.id.0);
            enc.write_str(&item.url);
            enc.write_opt_str(item.referrer.as_deref());
            enc.write_str(&item.save_dir);
            enc.write_str(&item.filename);
            enc.write_str(&item.final_path);
            enc.write_opt_str(item.mime_type.as_deref());
            enc.write_u8(item.state.tag());
            if let DownloadState::Failed(ref msg) = item.state {
                enc.write_str(msg);
            }
            enc.write_opt_str(item.resume.etag.as_deref());
            enc.write_opt_str(item.resume.last_modified.as_deref());
            enc.write_bool(item.resume.accept_ranges);
            enc.write_u64(item.resume.bytes_received);
            enc.write_opt_u64(item.resume.total_bytes);
            enc.write_opt_str(item.expected_sha256.as_deref());
            enc.write_opt_str(item.computed_sha256.as_deref());
            enc.write_bool(item.is_dangerous_type);
            enc.write_u64(item.created_at_ms);
            enc.write_u64(item.updated_at_ms);
            enc.write_opt_u64(item.completed_at_ms);
            enc.write_u32(item.retry_count);
        }

        let payload = enc.into_bytes();
        let mut out = Vec::with_capacity(14 + payload.len());
        out.extend_from_slice(&PERSIST_MAGIC);
        out.extend_from_slice(&PERSIST_VERSION.to_be_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        let mut crc = Crc32Hasher::new();
        crc.update(&out[..10]);
        crc.update(&payload);
        out.extend_from_slice(&crc.finalize().to_be_bytes());
        out.extend_from_slice(&payload);
        out
    }

    /// Restores a [`DownloadManager`] from a binary persistence blob.
    ///
    /// Any items that were `InProgress` when persisted are cleanly transitioned
    /// to `Paused` so the caller can resume them via HTTP `Range: bytes=N-`.
    pub fn deserialize_binary(bytes: &[u8]) -> Result<Self, DownloadError> {
        if bytes.len() < 14 {
            return Err(DownloadError::PersistenceCorrupt(
                "truncated persistence header".to_string(),
            ));
        }
        if bytes[0..4] != PERSIST_MAGIC {
            return Err(DownloadError::PersistenceCorrupt(
                "bad NDLM magic bytes".to_string(),
            ));
        }
        let version = u16::from_be_bytes([bytes[4], bytes[5]]);
        if version != PERSIST_VERSION {
            return Err(DownloadError::PersistenceCorrupt(format!(
                "unsupported version {}",
                version
            )));
        }
        let payload_len = u32::from_be_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) as usize;
        let expected_crc = u32::from_be_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]);
        if bytes.len() != 14 + payload_len {
            return Err(DownloadError::PersistenceCorrupt(
                "payload length mismatch".to_string(),
            ));
        }
        let payload = &bytes[14..];
        let mut crc = Crc32Hasher::new();
        crc.update(&bytes[..10]);
        crc.update(payload);
        let actual_crc = crc.finalize();
        if actual_crc != expected_crc {
            return Err(DownloadError::PersistenceCorrupt(format!(
                "CRC-32 mismatch: expected 0x{:08X}, got 0x{:08X}",
                expected_crc, actual_crc
            )));
        }

        let mut dec = BinaryDecoder::new(payload);
        let map_err = |e: crate::protocol::ProtocolError| {
            DownloadError::PersistenceCorrupt(e.to_string())
        };

        let max_concurrent = (dec.read_u64().map_err(map_err)? as usize).max(1);
        let next_id = dec.read_u64().map_err(map_err)?.max(1);
        let count = dec.read_count().map_err(map_err)?;

        let mut items = BTreeMap::new();
        let mut queue_order = VecDeque::new();

        for _ in 0..count {
            let id = DownloadId(dec.read_u64().map_err(map_err)?);
            let url = dec.read_str().map_err(map_err)?;
            let referrer = dec.read_opt_str().map_err(map_err)?;
            let save_dir = dec.read_str().map_err(map_err)?;
            let filename = dec.read_str().map_err(map_err)?;
            let final_path = dec.read_str().map_err(map_err)?;
            let mime_type = dec.read_opt_str().map_err(map_err)?;
            let state_tag = dec.read_u8().map_err(map_err)?;
            let state = match state_tag {
                0 => {
                    queue_order.push_back(id);
                    DownloadState::Queued
                }
                // Any in-flight download on crash/restart reloads as Paused for safe Range resume.
                1 | 2 => DownloadState::Paused,
                3 => DownloadState::Completed,
                4 => DownloadState::Failed(dec.read_str().map_err(map_err)?),
                5 => DownloadState::Cancelled,
                other => {
                    return Err(DownloadError::PersistenceCorrupt(format!(
                        "invalid DownloadState tag {}",
                        other
                    )));
                }
            };
            let etag = dec.read_opt_str().map_err(map_err)?;
            let last_modified = dec.read_opt_str().map_err(map_err)?;
            let accept_ranges = dec.read_bool().map_err(map_err)?;
            let bytes_received = dec.read_u64().map_err(map_err)?;
            let total_bytes = dec.read_opt_u64().map_err(map_err)?;
            let expected_sha256 = dec.read_opt_str().map_err(map_err)?;
            let computed_sha256 = dec.read_opt_str().map_err(map_err)?;
            let is_dangerous_type = dec.read_bool().map_err(map_err)?;
            let created_at_ms = dec.read_u64().map_err(map_err)?;
            let updated_at_ms = dec.read_u64().map_err(map_err)?;
            let completed_at_ms = dec.read_opt_u64().map_err(map_err)?;
            let retry_count = dec.read_u32().map_err(map_err)?;

            items.insert(
                id,
                DownloadItem {
                    id,
                    url,
                    referrer,
                    save_dir,
                    filename,
                    final_path,
                    mime_type,
                    state,
                    resume: RangeResumeState {
                        etag,
                        last_modified,
                        accept_ranges,
                        bytes_received,
                        total_bytes,
                    },
                    speed: SpeedEstimator::default(),
                    expected_sha256,
                    computed_sha256,
                    is_dangerous_type,
                    created_at_ms,
                    updated_at_ms,
                    completed_at_ms,
                    retry_count,
                    hasher: Sha256::new(),
                },
            );
        }

        dec.finish().map_err(map_err)?;
        Ok(Self {
            max_concurrent,
            next_id,
            items,
            queue_order,
            occupied_paths: BTreeSet::new(),
        })
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        // Incremental streaming test.
        let mut h = Sha256::new();
        h.update(b"abcdbcdecdefdefgefghfghighij");
        h.update(b"hijkijkljklmklmnlmnomnopnopq");
        assert_eq!(
            h.finalize_hex(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn rfc6266_filename_extraction_sanitization_and_deduplication() {
        let cd = parse_content_disposition(
            r#"attachment; filename="fallback.pdf"; filename*=UTF-8''%E2%9C%93%20Q4%20Report.pdf"#,
        )
        .unwrap();
        assert_eq!(cd.disposition_type, "attachment");
        assert_eq!(cd.filename.as_deref(), Some("✓ Q4 Report.pdf"));

        // Path traversal & Windows reserved names sanitized.
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("..\\..\\evil.exe"), "evil.exe");
        assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_filename("..."), "download");
        assert!(is_potentially_dangerous_filename("setup.exe"));
        assert!(!is_potentially_dangerous_filename("manual.pdf"));

        // Deduplication with normal and compound extensions.
        let mut existing = BTreeSet::new();
        existing.insert("file.pdf".to_string());
        existing.insert("file (1).pdf".to_string());
        existing.insert("backup.tar.gz".to_string());
        assert_eq!(deduplicate_filename("file.pdf", &existing), "file (2).pdf");
        assert_eq!(
            deduplicate_filename("backup.tar.gz", &existing),
            "backup (1).tar.gz"
        );
    }

    #[test]
    fn resumable_download_ewma_integrity_and_binary_persistence() {
        let payload = b"Nirvana sovereign browser download payload bytes 0123456789";
        let expected_hash = sha256_hex(payload);

        let mut dm = DownloadManager::new(2);
        let id = dm.enqueue(
            DownloadRequest {
                url: "https://cdn.nirvana.dev/releases/latest".to_string(),
                referrer: None,
                save_dir: "/downloads".to_string(),
                suggested_filename: None,
                content_disposition: Some("attachment; filename=\"nirvana.pdf\"".to_string()),
                mime_type: Some("application/pdf".to_string()),
                total_bytes: Some(payload.len() as u64),
                etag: Some("\"v1-etag\"".to_string()),
                last_modified: None,
                accept_ranges: true,
                expected_sha256: Some(expected_hash.clone()),
            },
            1_000,
        );

        assert_eq!(dm.get(id).unwrap().state, DownloadState::InProgress);
        assert_eq!(dm.get(id).unwrap().filename, "nirvana.pdf");

        // Receive first half.
        let split = payload.len() / 2;
        dm.receive_chunk(id, &payload[..split], 2_000).unwrap();
        assert!(dm.get(id).unwrap().speed_bps() > 0.0);
        assert!(dm.get(id).unwrap().eta_seconds().is_some());

        // Persist mid-download and reload -> InProgress becomes Paused with resume offset intact.
        let blob = dm.serialize_binary();
        let reloaded = DownloadManager::deserialize_binary(&blob).unwrap();
        assert_eq!(reloaded.get(id).unwrap().state, DownloadState::Paused);
        assert_eq!(
            reloaded.get(id).unwrap().resume.bytes_received,
            split as u64
        );
        let hdrs = reloaded.get(id).unwrap().resume_headers();
        assert_eq!(
            hdrs,
            vec![
                ("Range".to_string(), format!("bytes={}-", split)),
                ("If-Range".to_string(), "\"v1-etag\"".to_string()),
            ]
        );

        // Resume on live manager, finish second half, and verify SHA-256.
        dm.pause(id, 2_500).unwrap();
        let resume_hdrs = dm.resume(id, 3_000).unwrap();
        assert_eq!(resume_hdrs[0].1, format!("bytes={}-", split));
        let action = dm
            .apply_resume_response(
                id,
                206,
                Some(&format!("bytes {}-{}/{}", split, payload.len() - 1, payload.len())),
                3_100,
            )
            .unwrap();
        assert_eq!(action, ResumeResponseAction::AppendFromOffset(split as u64));

        dm.receive_chunk(id, &payload[split..], 4_000).unwrap();
        let digest = dm.complete(id, 4_100).unwrap();
        assert_eq!(digest, expected_hash);
        assert_eq!(dm.get(id).unwrap().state, DownloadState::Completed);
    }
}
