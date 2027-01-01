//! Protocol handler traits and implementations for local file and data URIs.

use crate::error::NetError;
use crate::response::Response;
use nirvana_url::Url;
use std::path::Path;

/// Interface for handling specific URL schemes (e.g. `http`, `file`, `data`).
pub trait ProtocolHandler: Send + Sync + std::fmt::Debug {
    /// Returns true if this handler can serve the given URL scheme.
    fn can_handle(&self, scheme: &str) -> bool;

    /// Fetches the resource located at the given URL.
    fn fetch(&self, url: &Url) -> Result<Response, NetError>;

    /// Fetches the resource located at the given URL with custom request headers.
    fn fetch_with_headers(&self, url: &Url, _headers: &[(&str, &str)]) -> Result<Response, NetError> {
        self.fetch(url)
    }

    /// Fetches a subresource (CSS, image, script) with tighter connect/transfer deadlines.
    fn fetch_fast_with_headers(&self, url: &Url, headers: &[(&str, &str)]) -> Result<Response, NetError> {
        self.fetch_with_headers(url, headers)
    }

    /// Sends a navigation request with a body: a form submitted with `method=post`
    /// (HTML §4.10.21.3 "submit as entity body"). Only network schemes take a body.
    /// A GET navigation whose redirect targets pass through `rewrite` before they are
    /// followed. Handlers that do not follow redirects themselves ignore it.
    fn fetch_navigation_rewriting(
        &self,
        url: &Url,
        headers: &[(&str, &str)],
        _rewrite: &crate::client::RedirectRewrite,
    ) -> Result<Response, NetError> {
        self.fetch_with_headers(url, headers)
    }

    fn send_navigation_with_body(
        &self,
        url: &Url,
        _headers: &[(&str, &str)],
        _content_type: &str,
        _body: &[u8],
    ) -> Result<Response, NetError> {
        Err(NetError::UnsupportedScheme(url.scheme().to_string()))
    }
}

/// Protocol handler for local `file://` URLs.
#[derive(Debug, Default)]
pub struct FileHandler;

impl ProtocolHandler for FileHandler {
    fn can_handle(&self, scheme: &str) -> bool {
        scheme.eq_ignore_ascii_case("file")
    }

    fn fetch(&self, url: &Url) -> Result<Response, NetError> {
        let decoded_path = percent_decode_str(url.path());
        let mut path_str = decoded_path.as_str();

        // On Windows, strip leading slash for drive-letter paths (e.g. "/C:/path" -> "C:/path")
        if path_str.len() >= 3
            && path_str.starts_with('/')
            && path_str.as_bytes()[1].is_ascii_alphabetic()
            && path_str.as_bytes()[2] == b':'
        {
            path_str = &path_str[1..];
        }

        let path = Path::new(path_str);
        let bytes = std::fs::read(path)?;
        let mime = guess_mime_type(path);

        Ok(Response::ok(bytes, Some(mime.to_string())))
    }
}

fn percent_decode_str(input: &str) -> String {
    String::from_utf8_lossy(&percent_decode(input)).into_owned()
}

/// Protocol handler for `data:` inline URIs.
#[derive(Debug, Default)]
pub struct DataUriHandler;

impl ProtocolHandler for DataUriHandler {
    fn can_handle(&self, scheme: &str) -> bool {
        scheme.eq_ignore_ascii_case("data")
    }

    fn fetch(&self, url: &Url) -> Result<Response, NetError> {
        let (body, mime) = process_data_url(url.path())?;
        Ok(Response::ok(body, Some(mime)))
    }
}

/// The fetch standard's data: URL processor, given everything after `data:`. Returns the
/// body and its MIME type, or an error where the standard returns failure.
pub fn process_data_url(payload: &str) -> Result<(Vec<u8>, String), NetError> {
    let comma_idx = payload
        .find(',')
        .ok_or_else(|| NetError::DataUriDecodeError("Missing comma in data URI".to_string()))?;
    let mut mime = payload[..comma_idx].trim_matches(is_ascii_ws_char);
    let encoded = &payload[comma_idx + 1..];
    let body = if encoded.as_bytes().contains(&b'%') {
        std::borrow::Cow::Owned(percent_decode(encoded))
    } else {
        std::borrow::Cow::Borrowed(encoded.as_bytes())
    };

    // `;base64`, any spaces before the word, any case.
    let mut is_base64 = false;
    if mime.len() >= 6 && mime.is_char_boundary(mime.len() - 6) {
        let (head, word) = mime.split_at(mime.len() - 6);
        let head = head.trim_end_matches(' ');
        if word.eq_ignore_ascii_case("base64") && head.ends_with(';') {
            is_base64 = true;
            mime = &head[..head.len() - 1];
        }
    }
    let body = if is_base64 {
        forgiving_base64_decode(&body)
            .ok_or_else(|| NetError::DataUriDecodeError("Invalid base64 in data URI".to_string()))?
    } else {
        body.into_owned()
    };
    let mime = if mime.starts_with(';') {
        format!("text/plain{mime}")
    } else if mime.is_empty() || !mime.contains('/') {
        "text/plain;charset=US-ASCII".to_string()
    } else {
        mime.to_string()
    };
    Ok((body, mime))
}

fn is_ascii_ws_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{0C}' | '\r' | ' ')
}

const B64_INVALID: u8 = 0xFF;
const B64_SPACE: u8 = 0xFE;

const B64_TABLE: [u8; 256] = {
    let mut t = [B64_INVALID; 256];
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut i = 0;
    while i < 64 {
        t[alphabet[i] as usize] = i as u8;
        i += 1;
    }
    t[b'\t' as usize] = B64_SPACE;
    t[b'\n' as usize] = B64_SPACE;
    t[0x0C] = B64_SPACE;
    t[b'\r' as usize] = B64_SPACE;
    t[b' ' as usize] = B64_SPACE;
    t
};

/// The infra standard's forgiving-base64 decode: ASCII whitespace is ignored, one or two
/// `=` may close a length that is a multiple of four, and anything else outside the
/// alphabet, or a length that leaves one stray character, is a failure.
pub fn forgiving_base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let cleaned;
    let mut data: &[u8] = input;
    if input.iter().any(|&b| B64_TABLE[b as usize] == B64_SPACE) {
        cleaned = input
            .iter()
            .copied()
            .filter(|&b| B64_TABLE[b as usize] != B64_SPACE)
            .collect::<Vec<u8>>();
        data = &cleaned;
    }
    if data.len().is_multiple_of(4) {
        if let Some(rest) = data.strip_suffix(b"==") {
            data = rest;
        } else if let Some(rest) = data.strip_suffix(b"=") {
            data = rest;
        }
    }
    if data.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() / 4 * 3 + 2);
    let (chunks, rem) = data.as_chunks::<4>();
    let mut bad = 0u8;
    for c in chunks {
        let a = B64_TABLE[c[0] as usize];
        let b = B64_TABLE[c[1] as usize];
        let d = B64_TABLE[c[2] as usize];
        let e = B64_TABLE[c[3] as usize];
        // Valid values are below 64, so any invalid byte sets bit 7.
        bad |= a | b | d | e;
        let n = (u32::from(a) << 18) | (u32::from(b) << 12) | (u32::from(d) << 6) | u32::from(e);
        out.extend_from_slice(&[(n >> 16) as u8, (n >> 8) as u8, n as u8]);
    }
    if !rem.is_empty() {
        let mut n = 0u32;
        for (i, &ch) in rem.iter().enumerate() {
            let v = B64_TABLE[ch as usize];
            bad |= v;
            n |= u32::from(v & 0x3F) << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if rem.len() == 3 {
            out.push((n >> 8) as u8);
        }
    }
    if bad & 0x80 != 0 {
        return None;
    }
    Some(out)
}

fn guess_mime_type(path: &Path) -> &'static str {
    match path.extension().and_then(|ext| ext.to_str()).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("html" | "htm") => "text/html",
        Some("xhtml" | "xht") => "application/xhtml+xml",
        Some("css") => "text/css",
        Some("js" | "mjs") => "application/javascript",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("bmp") => "image/bmp",
        Some("ico") => "image/x-icon",
        Some("svg") => "image/svg+xml",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("txt" | "log" | "text") => "text/plain",
        Some("md" | "markdown") => "text/markdown",
        Some("csv") => "text/csv",
        _ => "application/octet-stream",
    }
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2]))
        {
            output.push(hi << 4 | lo);
            i += 3;
            continue;
        }
        output.push(bytes[i]);
        i += 1;
    }
    output
}
