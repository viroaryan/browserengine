//! Sovereign RFC 6455 WebSocket server, framing codec, pure-Rust SHA-1 + Base64 handshake,
//! DevTools HTTP discovery endpoints (`/json/version`, `/json/list`, `/json/protocol`),
//! and strict loopback-only (`127.0.0.1` / `::1`) + DNS-rebinding security guards.
//!
//! Zero external dependencies, 100% safe Rust (`#![forbid(unsafe_code)]`).

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::json::{JsonArrayBuilder, JsonObjectBuilder, JsonValue};

/// RFC 6455 §1.3 WebSocket handshake magic GUID.
pub const WS_HANDSHAKE_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Default maximum incoming WebSocket message size (16 MiB).
pub const DEFAULT_MAX_MESSAGE_SIZE: usize = 16 * 1024 * 1024;

/// Default maximum HTTP request header block size (64 KiB).
pub const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;

/// Default maximum control frame payload size per RFC 6455 §5.5 (125 bytes).
pub const MAX_CONTROL_FRAME_PAYLOAD: usize = 125;

// ============================================================================
// Pure-Rust FIPS 180-4 SHA-1 Implementation (for RFC 6455 Sec-WebSocket-Accept)
// ============================================================================

/// Incremental pure-Rust SHA-1 hasher (FIPS 180-4).
///
/// Used exclusively for RFC 6455 §4.2.2 `Sec-WebSocket-Accept` computation.
#[derive(Debug, Clone)]
pub struct Sha1 {
    state: [u32; 5],
    buffer: [u8; 64],
    buffer_len: usize,
    total_len_bytes: u64,
}

impl Default for Sha1 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha1 {
    /// Creates a new SHA-1 hasher initialized to the FIPS 180-4 IV.
    pub const fn new() -> Self {
        Self {
            state: [
                0x6745_2301,
                0xEFCD_AB89,
                0x98BA_DCFE,
                0x1032_5476,
                0xC3D2_E1F0,
            ],
            buffer: [0u8; 64],
            buffer_len: 0,
            total_len_bytes: 0,
        }
    }

    /// Feeds bytes into the SHA-1 state.
    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len_bytes = self.total_len_bytes.wrapping_add(data.len() as u64);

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

    /// Finalizes the hash and returns the 20-byte SHA-1 digest.
    pub fn finalize(mut self) -> [u8; 20] {
        let total_bits = self.total_len_bytes.wrapping_mul(8);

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
        let block = self.buffer;
        self.compress(&block);

        let mut digest = [0u8; 20];
        for (i, word) in self.state.iter().enumerate() {
            digest[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    /// Convenience one-shot SHA-1 digest function.
    pub fn digest(data: &[u8]) -> [u8; 20] {
        let mut h = Self::new();
        h.update(data);
        h.finalize()
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let mut a = self.state[0];
        let mut b = self.state[1];
        let mut c = self.state[2];
        let mut d = self.state[3];
        let mut e = self.state[4];

        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC_u32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
    }
}

// ============================================================================
// Pure-Rust RFC 4648 Base64 Codec
// ============================================================================

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Errors returned by [`base64_decode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Base64Error {
    /// Input length (excluding whitespace) is not a multiple of 4.
    InvalidLength(usize),
    /// Encountered a byte outside the RFC 4648 standard Base64 alphabet.
    InvalidByte { offset: usize, byte: u8 },
    /// Misplaced `=` padding character.
    InvalidPadding,
}

impl fmt::Display for Base64Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength(n) => write!(f, "invalid base64 length: {n}"),
            Self::InvalidByte { offset, byte } => {
                write!(f, "invalid base64 byte 0x{byte:02X} at offset {offset}")
            }
            Self::InvalidPadding => write!(f, "invalid base64 padding"),
        }
    }
}

impl std::error::Error for Base64Error {}

/// Encodes arbitrary bytes into standard RFC 4648 Base64 with `=` padding.
pub fn base64_encode(input: &[u8]) -> String {
    if input.is_empty() {
        return String::new();
    }
    let out_len = input.len().div_ceil(3) * 4;
    let mut out = String::with_capacity(out_len);

    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };

        let n = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);

        out.push(BASE64_ALPHABET[((n >> 18) & 0x3F) as usize] as char);
        out.push(BASE64_ALPHABET[((n >> 12) & 0x3F) as usize] as char);

        if chunk.len() > 1 {
            out.push(BASE64_ALPHABET[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }

        if chunk.len() > 2 {
            out.push(BASE64_ALPHABET[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Decodes a standard RFC 4648 Base64 string (ignoring ASCII whitespace).
pub fn base64_decode(input: &str) -> Result<Vec<u8>, Base64Error> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .collect();

    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if !clean.len().is_multiple_of(4) {
        return Err(Base64Error::InvalidLength(clean.len()));
    }

    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    let total_chunks = clean.len() / 4;

    for (chunk_idx, chunk) in clean.as_chunks::<4>().0.iter().enumerate() {
        let is_last = chunk_idx + 1 == total_chunks;
        let v0 = decode_b64_digit(chunk[0], chunk_idx * 4)?;
        let v1 = decode_b64_digit(chunk[1], chunk_idx * 4 + 1)?;

        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return Err(Base64Error::InvalidPadding);
            }
            out.push((v0 << 2) | (v1 >> 4));
        } else if chunk[3] == b'=' {
            if !is_last {
                return Err(Base64Error::InvalidPadding);
            }
            let v2 = decode_b64_digit(chunk[2], chunk_idx * 4 + 2)?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
        } else {
            let v2 = decode_b64_digit(chunk[2], chunk_idx * 4 + 2)?;
            let v3 = decode_b64_digit(chunk[3], chunk_idx * 4 + 3)?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
            out.push((v2 << 6) | v3);
        }
    }
    Ok(out)
}

fn decode_b64_digit(b: u8, offset: usize) -> Result<u8, Base64Error> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(Base64Error::InvalidByte { offset, byte: b }),
    }
}

/// Computes the RFC 6455 §4.2.2 `Sec-WebSocket-Accept` response header value
/// from the client's `Sec-WebSocket-Key`.
pub fn compute_websocket_accept(client_key: &str) -> String {
    let mut sha1 = Sha1::new();
    sha1.update(client_key.trim().as_bytes());
    sha1.update(WS_HANDSHAKE_GUID.as_bytes());
    base64_encode(&sha1.finalize())
}

// ============================================================================
// Loopback-Only Security Guard & DNS Rebinding Protection
// ============================================================================

/// Security errors raised when a bind address or HTTP `Host` header violates
/// the loopback-only DevTools policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecurityError {
    /// Attempted to bind the DevTools server to a non-loopback IP address.
    NonLoopbackBind(SocketAddr),
    /// HTTP `Host` header was missing or resolved to a non-loopback origin (DNS rebinding).
    InvalidHostHeader(String),
    /// Remote peer IP is not loopback.
    NonLoopbackPeer(SocketAddr),
}

impl fmt::Display for SecurityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonLoopbackBind(addr) => write!(
                f,
                "security violation: DevTools server must bind to loopback (127.0.0.1/::1), got {addr}"
            ),
            Self::InvalidHostHeader(host) => write!(
                f,
                "security violation: rejected non-loopback Host header '{host}' (DNS rebinding guard)"
            ),
            Self::NonLoopbackPeer(addr) => write!(
                f,
                "security violation: rejected non-loopback peer connection from {addr}"
            ),
        }
    }
}

impl std::error::Error for SecurityError {}

/// Verifies that `addr` is strictly a loopback address (`127.0.0.1` or `::1`).
///
/// Rejects `0.0.0.0`, `::`, LAN, and public IP addresses to prevent remote code execution
/// via exposed DevTools ports.
pub fn validate_loopback_addr(addr: SocketAddr) -> Result<SocketAddr, SecurityError> {
    if addr.ip().is_loopback() {
        Ok(addr)
    } else {
        Err(SecurityError::NonLoopbackBind(addr))
    }
}

/// Verifies that an incoming HTTP `Host` header refers only to a loopback host
/// (`localhost`, `127.0.0.1`, `[::1]`) with an optional port, mitigating DNS rebinding.
pub fn validate_host_header(host: &str) -> Result<(), SecurityError> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err(SecurityError::InvalidHostHeader(String::new()));
    }

    let hostname = if let Some(rest) = trimmed.strip_prefix('[') {
        match rest.split_once(']') {
            Some((ipv6, port_part)) => {
                if !port_part.is_empty()
                    && (!port_part.starts_with(':')
                        || port_part[1..].is_empty()
                        || !port_part[1..].bytes().all(|b| b.is_ascii_digit()))
                {
                    return Err(SecurityError::InvalidHostHeader(trimmed.to_string()));
                }
                ipv6
            }
            None => return Err(SecurityError::InvalidHostHeader(trimmed.to_string())),
        }
    } else if let Some((h, p)) = trimmed.rsplit_once(':') {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return Err(SecurityError::InvalidHostHeader(trimmed.to_string()));
        }
        h
    } else {
        trimmed
    };

    if hostname.eq_ignore_ascii_case("localhost") {
        return Ok(());
    }
    if let Ok(ip) = hostname.parse::<IpAddr>()
        && ip.is_loopback()
    {
        return Ok(());
    }
    Err(SecurityError::InvalidHostHeader(trimmed.to_string()))
}

// ============================================================================
// HTTP/1.1 Request Parser & Response Builder (Discovery & Upgrade Handshake)
// ============================================================================

/// Minimal HTTP/1.1 request parsed from a DevTools TCP stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    /// Request method (`"GET"`, `"POST"`, `"OPTIONS"`, etc.).
    pub method: String,
    /// Full request target including optional query string (e.g. `"/json/list?foo=1"`).
    pub target: String,
    /// Path component without query string.
    pub path: String,
    /// Query string component (without leading `'?'`), if present.
    pub query: Option<String>,
    /// HTTP version string (e.g. `"HTTP/1.1"`).
    pub version: String,
    /// Lowercased header name -> value map.
    pub headers: HashMap<String, String>,
}

/// Errors encountered while parsing an incoming HTTP/1.1 request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpParseError {
    /// Request headers exceeded [`MAX_HTTP_HEADER_BYTES`].
    HeaderTooLarge,
    /// Incomplete request before `\r\n\r\n`.
    Incomplete,
    /// Malformed request line or header syntax.
    Malformed(String),
    /// Underlying I/O error.
    Io(String),
}

impl fmt::Display for HttpParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HeaderTooLarge => write!(f, "HTTP request headers exceeded maximum size"),
            Self::Incomplete => write!(f, "incomplete HTTP request"),
            Self::Malformed(msg) => write!(f, "malformed HTTP request: {msg}"),
            Self::Io(msg) => write!(f, "HTTP I/O error: {msg}"),
        }
    }
}

impl std::error::Error for HttpParseError {}

impl HttpRequest {
    /// Reads and parses an HTTP/1.1 request head from `reader`.
    pub fn read_from<R: Read>(reader: &mut R) -> Result<Self, HttpParseError> {
        let mut buf = Vec::with_capacity(1024);
        let mut byte = [0u8; 1];

        loop {
            match reader.read(&mut byte) {
                Ok(0) => {
                    if buf.is_empty() {
                        return Err(HttpParseError::Incomplete);
                    }
                    break;
                }
                Ok(_) => {
                    buf.push(byte[0]);
                    if buf.len() > MAX_HTTP_HEADER_BYTES {
                        return Err(HttpParseError::HeaderTooLarge);
                    }
                    if buf.ends_with(b"\r\n\r\n") {
                        break;
                    }
                }
                Err(err) => return Err(HttpParseError::Io(err.to_string())),
            }
        }
        Self::parse(&buf)
    }

    /// Parses an HTTP/1.1 request from raw bytes.
    pub fn parse(raw: &[u8]) -> Result<Self, HttpParseError> {
        let text = std::str::from_utf8(raw)
            .map_err(|_| HttpParseError::Malformed("non-UTF-8 HTTP headers".to_string()))?;
        let head = text
            .split_once("\r\n\r\n")
            .map(|(h, _)| h)
            .ok_or(HttpParseError::Incomplete)?;

        let mut lines = head.split("\r\n");
        let request_line = lines
            .next()
            .ok_or_else(|| HttpParseError::Malformed("missing request line".to_string()))?;
        let mut parts = request_line.split_whitespace();
        let method = parts
            .next()
            .ok_or_else(|| HttpParseError::Malformed("missing HTTP method".to_string()))?
            .to_string();
        let target = parts
            .next()
            .ok_or_else(|| HttpParseError::Malformed("missing request target".to_string()))?
            .to_string();
        let version = parts
            .next()
            .ok_or_else(|| HttpParseError::Malformed("missing HTTP version".to_string()))?
            .to_string();

        if !version.starts_with("HTTP/1.") {
            return Err(HttpParseError::Malformed(format!(
                "unsupported HTTP version '{version}'"
            )));
        }

        let (path, query) = match target.split_once('?') {
            Some((p, q)) => (p.to_string(), Some(q.to_string())),
            None => (target.clone(), None),
        };

        let mut headers = HashMap::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let (name, value) = line.split_once(':').ok_or_else(|| {
                HttpParseError::Malformed(format!("malformed header line '{line}'"))
            })?;
            let key = name.trim().to_ascii_lowercase();
            let val = value.trim().to_string();
            headers
                .entry(key)
                .and_modify(|existing: &mut String| {
                    existing.push_str(", ");
                    existing.push_str(&val);
                })
                .or_insert(val);
        }

        Ok(Self {
            method,
            target,
            path,
            query,
            version,
            headers,
        })
    }

    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
    }

    /// Returns `true` if this request is a valid RFC 6455 WebSocket upgrade request.
    pub fn is_websocket_upgrade(&self) -> bool {
        if !self.method.eq_ignore_ascii_case("GET") {
            return false;
        }
        let has_upgrade = self
            .header("upgrade")
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
        let has_connection_upgrade = self.header("connection").is_some_and(|v| {
            v.split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case("upgrade"))
        });
        let version_ok = self.header("sec-websocket-version") == Some("13");
        let has_key = self
            .header("sec-websocket-key")
            .is_some_and(|k| !k.trim().is_empty());

        has_upgrade && has_connection_upgrade && version_ok && has_key
    }
}

/// HTTP/1.1 response builder for discovery endpoints and WebSocket upgrade handshakes.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    /// HTTP status code (e.g. `200`, `101`, `400`, `403`, `404`).
    pub status_code: u16,
    /// HTTP reason phrase.
    pub reason: String,
    /// Ordered HTTP response headers.
    pub headers: Vec<(String, String)>,
    /// Response body bytes.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Creates a new response with status code and reason phrase.
    pub fn new(status_code: u16, reason: impl Into<String>) -> Self {
        Self {
            status_code,
            reason: reason.into(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// Adds a header to the response.
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Sets the response body bytes.
    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    /// Builds a `200 OK` JSON response.
    pub fn json(value: &JsonValue) -> Self {
        let text = value.to_json_pretty();
        Self::new(200, "OK")
            .with_header("Content-Type", "application/json; charset=UTF-8")
            .with_header("Cache-Control", "no-cache")
            .with_body(text.into_bytes())
    }

    /// Builds a `200 OK` HTML response.
    pub fn html(html: impl Into<String>) -> Self {
        Self::new(200, "OK")
            .with_header("Content-Type", "text/html; charset=UTF-8")
            .with_header("Cache-Control", "no-cache")
            .with_body(html.into().into_bytes())
    }

    /// Builds a `101 Switching Protocols` RFC 6455 WebSocket upgrade response.
    pub fn websocket_upgrade(client_key: &str) -> Self {
        let accept = compute_websocket_accept(client_key);
        Self::new(101, "Switching Protocols")
            .with_header("Upgrade", "websocket")
            .with_header("Connection", "Upgrade")
            .with_header("Sec-WebSocket-Accept", accept)
    }

    /// Builds a plain-text error response.
    pub fn error(status_code: u16, reason: &str, message: &str) -> Self {
        Self::new(status_code, reason)
            .with_header("Content-Type", "text/plain; charset=UTF-8")
            .with_body(message.as_bytes().to_vec())
    }

    /// Serializes the response into wire-ready HTTP/1.1 bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut head = format!("HTTP/1.1 {} {}\r\n", self.status_code, self.reason);
        let mut has_content_length = false;
        for (name, value) in &self.headers {
            if name.eq_ignore_ascii_case("content-length") {
                has_content_length = true;
            }
            head.push_str(name);
            head.push_str(": ");
            head.push_str(value);
            head.push_str("\r\n");
        }
        if !has_content_length && self.status_code != 101 {
            head.push_str(&format!("Content-Length: {}\r\n", self.body.len()));
        }
        head.push_str("\r\n");

        let mut bytes = head.into_bytes();
        bytes.extend_from_slice(&self.body);
        bytes
    }

    /// Writes this response to `writer` and flushes it.
    pub fn write_to<W: Write>(&self, writer: &mut W) -> io::Result<()> {
        writer.write_all(&self.to_bytes())?;
        writer.flush()
    }
}

// ============================================================================
// RFC 6455 WebSocket Frame Codec & Fragment Reassembly
// ============================================================================

/// WebSocket frame opcodes defined by RFC 6455 §5.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WsOpcode {
    /// `0x0`: Continuation frame for a fragmented message.
    Continuation = 0x0,
    /// `0x1`: UTF-8 text frame.
    Text = 0x1,
    /// `0x2`: Binary frame.
    Binary = 0x2,
    /// `0x8`: Connection close control frame.
    Close = 0x8,
    /// `0x9`: Ping control frame.
    Ping = 0x9,
    /// `0xA`: Pong control frame.
    Pong = 0xA,
}

impl WsOpcode {
    /// Converts a raw 4-bit opcode nibble to [`WsOpcode`].
    pub fn from_u8(raw: u8) -> Result<Self, WsFrameError> {
        match raw & 0x0F {
            0x0 => Ok(Self::Continuation),
            0x1 => Ok(Self::Text),
            0x2 => Ok(Self::Binary),
            0x8 => Ok(Self::Close),
            0x9 => Ok(Self::Ping),
            0xA => Ok(Self::Pong),
            other => Err(WsFrameError::InvalidOpcode(other)),
        }
    }

    /// Returns `true` for control frames (`Close`, `Ping`, `Pong`).
    #[inline]
    pub const fn is_control(self) -> bool {
        (self as u8) >= 0x8
    }
}

/// Standard RFC 6455 §7.4.1 WebSocket close status codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsCloseCode {
    /// `1000`: Normal closure.
    Normal,
    /// `1001`: Endpoint going away.
    GoingAway,
    /// `1002`: Protocol error.
    ProtocolError,
    /// `1003`: Unsupported data type.
    UnsupportedData,
    /// `1007`: Invalid UTF-8 payload in text frame.
    InvalidPayload,
    /// `1008`: Policy violation.
    PolicyViolation,
    /// `1009`: Message too big.
    MessageTooBig,
    /// `1011`: Unexpected server error.
    InternalError,
    /// Application or custom status code.
    Custom(u16),
}

impl WsCloseCode {
    /// Returns the numeric 16-bit status code.
    pub const fn as_u16(self) -> u16 {
        match self {
            Self::Normal => 1000,
            Self::GoingAway => 1001,
            Self::ProtocolError => 1002,
            Self::UnsupportedData => 1003,
            Self::InvalidPayload => 1007,
            Self::PolicyViolation => 1008,
            Self::MessageTooBig => 1009,
            Self::InternalError => 1011,
            Self::Custom(code) => code,
        }
    }

    /// Converts a raw 16-bit status code into [`WsCloseCode`].
    pub const fn from_u16(code: u16) -> Self {
        match code {
            1000 => Self::Normal,
            1001 => Self::GoingAway,
            1002 => Self::ProtocolError,
            1003 => Self::UnsupportedData,
            1007 => Self::InvalidPayload,
            1008 => Self::PolicyViolation,
            1009 => Self::MessageTooBig,
            1011 => Self::InternalError,
            other => Self::Custom(other),
        }
    }
}

/// Errors produced by the RFC 6455 frame codec or fragment reassembler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsFrameError {
    /// Unexpected EOF while reading frame header or payload.
    UnexpectedEof,
    /// Non-zero RSV1/RSV2/RSV3 bit when no extension was negotiated.
    ReservedBitsSet(u8),
    /// Unknown or reserved 4-bit opcode.
    InvalidOpcode(u8),
    /// Control frame had `FIN = 0` (RFC 6455 §5.5 forbids fragmented control frames).
    FragmentedControlFrame,
    /// Control frame payload exceeded 125 bytes (RFC 6455 §5.5).
    ControlFrameTooLarge(usize),
    /// Client-to-server frame was not masked (RFC 6455 §5.1).
    UnmaskedClientFrame,
    /// 64-bit payload length had its most significant bit set (RFC 6455 §5.2).
    InvalidPayloadLength,
    /// Frame or reassembled message exceeded configured maximum size.
    MessageTooLarge { size: usize, limit: usize },
    /// Unexpected continuation frame without an active fragmented message.
    UnexpectedContinuation,
    /// New data frame started while a fragmented message was still in progress.
    InterleavedDataFrame,
    /// Text message or Close reason contained invalid UTF-8.
    InvalidUtf8,
    /// Close frame payload had length 1 (must be 0 or >= 2).
    InvalidClosePayload,
    /// Underlying I/O error.
    Io(String),
}

impl fmt::Display for WsFrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => write!(f, "unexpected EOF reading WebSocket frame"),
            Self::ReservedBitsSet(rsv) => write!(f, "non-zero WebSocket RSV bits: 0x{rsv:X}"),
            Self::InvalidOpcode(op) => write!(f, "invalid WebSocket opcode: 0x{op:X}"),
            Self::FragmentedControlFrame => write!(f, "control frame must not be fragmented"),
            Self::ControlFrameTooLarge(n) => write!(f, "control frame payload too large: {n} bytes"),
            Self::UnmaskedClientFrame => write!(f, "client-to-server frame must be masked"),
            Self::InvalidPayloadLength => write!(f, "invalid 64-bit WebSocket payload length"),
            Self::MessageTooLarge { size, limit } => {
                write!(f, "WebSocket message size {size} exceeds limit {limit}")
            }
            Self::UnexpectedContinuation => write!(f, "unexpected continuation frame"),
            Self::InterleavedDataFrame => {
                write!(f, "data frame interleaved inside fragmented message")
            }
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 in WebSocket text payload"),
            Self::InvalidClosePayload => write!(f, "invalid Close frame payload length (1 byte)"),
            Self::Io(msg) => write!(f, "WebSocket I/O error: {msg}"),
        }
    }
}

impl std::error::Error for WsFrameError {}

/// A single RFC 6455 WebSocket frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsFrame {
    /// Final fragment indicator (`FIN` bit).
    pub fin: bool,
    /// Frame opcode.
    pub opcode: WsOpcode,
    /// Optional 4-byte masking key (`Some` for client-to-server frames, `None` for server-to-client).
    pub mask: Option<[u8; 4]>,
    /// Unmasked application payload bytes.
    pub payload: Vec<u8>,
}

impl WsFrame {
    /// Constructs an unmasked final Text frame (server -> client).
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            fin: true,
            opcode: WsOpcode::Text,
            mask: None,
            payload: text.into().into_bytes(),
        }
    }

    /// Constructs an unmasked final Binary frame (server -> client).
    pub fn binary(data: impl Into<Vec<u8>>) -> Self {
        Self {
            fin: true,
            opcode: WsOpcode::Binary,
            mask: None,
            payload: data.into(),
        }
    }

    /// Constructs a Ping control frame.
    pub fn ping(data: impl Into<Vec<u8>>) -> Self {
        Self {
            fin: true,
            opcode: WsOpcode::Ping,
            mask: None,
            payload: data.into(),
        }
    }

    /// Constructs a Pong control frame echoing the Ping payload.
    pub fn pong(data: impl Into<Vec<u8>>) -> Self {
        Self {
            fin: true,
            opcode: WsOpcode::Pong,
            mask: None,
            payload: data.into(),
        }
    }

    /// Constructs a Close control frame with status code and UTF-8 reason.
    pub fn close(code: WsCloseCode, reason: &str) -> Self {
        let mut payload = Vec::with_capacity(2 + reason.len());
        payload.extend_from_slice(&code.as_u16().to_be_bytes());
        let max_reason = MAX_CONTROL_FRAME_PAYLOAD - 2;
        let reason_bytes = reason.as_bytes();
        let take = reason_bytes.len().min(max_reason);
        // Ensure we don't slice mid-UTF-8 character.
        let mut end = take;
        while end > 0 && !reason.is_char_boundary(end) {
            end -= 1;
        }
        payload.extend_from_slice(&reason_bytes[..end]);
        Self {
            fin: true,
            opcode: WsOpcode::Close,
            mask: None,
            payload,
        }
    }

    /// Attaches a 4-byte masking key (for client-to-server frames).
    pub fn with_mask(mut self, mask: [u8; 4]) -> Self {
        self.mask = Some(mask);
        self
    }

    /// Sets the `FIN` bit on this frame.
    pub fn with_fin(mut self, fin: bool) -> Self {
        self.fin = fin;
        self
    }

    /// Parses the close code and reason from a `Close` frame payload.
    pub fn parse_close_payload(&self) -> Result<(Option<WsCloseCode>, String), WsFrameError> {
        if self.payload.is_empty() {
            return Ok((None, String::new()));
        }
        if self.payload.len() == 1 {
            return Err(WsFrameError::InvalidClosePayload);
        }
        let code = u16::from_be_bytes([self.payload[0], self.payload[1]]);
        let reason = std::str::from_utf8(&self.payload[2..])
            .map_err(|_| WsFrameError::InvalidUtf8)?
            .to_string();
        Ok((Some(WsCloseCode::from_u16(code)), reason))
    }

    /// Encodes this frame into RFC 6455 wire bytes.
    pub fn encode(&self) -> Vec<u8> {
        let len = self.payload.len();
        let header_cap = 2 + if len < 126 {
            0
        } else if len <= u16::MAX as usize {
            2
        } else {
            8
        } + if self.mask.is_some() { 4 } else { 0 };

        let mut out = Vec::with_capacity(header_cap + len);
        let b0 = (if self.fin { 0x80 } else { 0x00 }) | (self.opcode as u8 & 0x0F);
        out.push(b0);

        let mask_bit = if self.mask.is_some() { 0x80 } else { 0x00 };
        if len < 126 {
            out.push(mask_bit | (len as u8));
        } else if len <= u16::MAX as usize {
            out.push(mask_bit | 126);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            out.push(mask_bit | 127);
            out.extend_from_slice(&(len as u64).to_be_bytes());
        }

        if let Some(mask) = self.mask {
            out.extend_from_slice(&mask);
            let start = out.len();
            out.extend_from_slice(&self.payload);
            apply_mask(&mut out[start..], mask);
        } else {
            out.extend_from_slice(&self.payload);
        }

        out
    }

    /// Reads and validates a single RFC 6455 frame from `reader`.
    ///
    /// When `require_masked` is `true` (server reading from client), any unmasked frame
    /// is rejected with [`WsFrameError::UnmaskedClientFrame`].
    pub fn read_from<R: Read>(
        reader: &mut R,
        require_masked: bool,
        max_payload_size: usize,
    ) -> Result<Self, WsFrameError> {
        let mut head = [0u8; 2];
        read_exact_ws(reader, &mut head)?;

        let fin = (head[0] & 0x80) != 0;
        let rsv = (head[0] >> 4) & 0x07;
        if rsv != 0 {
            return Err(WsFrameError::ReservedBitsSet(rsv));
        }
        let opcode = WsOpcode::from_u8(head[0] & 0x0F)?;

        let masked = (head[1] & 0x80) != 0;
        if require_masked && !masked {
            return Err(WsFrameError::UnmaskedClientFrame);
        }

        let len_code = head[1] & 0x7F;
        let payload_len: usize = match len_code {
            0..=125 => usize::from(len_code),
            126 => {
                let mut ext = [0u8; 2];
                read_exact_ws(reader, &mut ext)?;
                usize::from(u16::from_be_bytes(ext))
            }
            127 => {
                let mut ext = [0u8; 8];
                read_exact_ws(reader, &mut ext)?;
                let raw_u64 = u64::from_be_bytes(ext);
                if (raw_u64 & (1u64 << 63)) != 0 {
                    return Err(WsFrameError::InvalidPayloadLength);
                }
                usize::try_from(raw_u64).map_err(|_| WsFrameError::MessageTooLarge {
                    size: usize::MAX,
                    limit: max_payload_size,
                })?
            }
            _ => unreachable!(),
        };

        if opcode.is_control() {
            if !fin {
                return Err(WsFrameError::FragmentedControlFrame);
            }
            if payload_len > MAX_CONTROL_FRAME_PAYLOAD {
                return Err(WsFrameError::ControlFrameTooLarge(payload_len));
            }
        }

        if payload_len > max_payload_size {
            return Err(WsFrameError::MessageTooLarge {
                size: payload_len,
                limit: max_payload_size,
            });
        }

        let mask = if masked {
            let mut key = [0u8; 4];
            read_exact_ws(reader, &mut key)?;
            Some(key)
        } else {
            None
        };

        let mut payload = vec![0u8; payload_len];
        if payload_len > 0 {
            read_exact_ws(reader, &mut payload)?;
            if let Some(key) = mask {
                apply_mask(&mut payload, key);
            }
        }

        Ok(Self {
            fin,
            opcode,
            mask,
            payload,
        })
    }

    /// Decodes a single frame from an in-memory byte slice, returning `(frame, bytes_consumed)`.
    pub fn decode_from_slice(
        data: &[u8],
        require_masked: bool,
        max_payload_size: usize,
    ) -> Result<(Self, usize), WsFrameError> {
        let mut cursor = io::Cursor::new(data);
        let frame = Self::read_from(&mut cursor, require_masked, max_payload_size)?;
        Ok((frame, cursor.position() as usize))
    }
}

/// Applies the RFC 6455 §5.3 4-byte XOR masking transform in place.
///
/// Masking and unmasking are identical involutions.
#[inline]
pub fn apply_mask(payload: &mut [u8], mask: [u8; 4]) {
    for (idx, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[idx & 3];
    }
}

fn read_exact_ws<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<(), WsFrameError> {
    let mut read_so_far = 0;
    while read_so_far < buf.len() {
        match reader.read(&mut buf[read_so_far..]) {
            Ok(0) => return Err(WsFrameError::UnexpectedEof),
            Ok(n) => read_so_far += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(WsFrameError::Io(err.to_string())),
        }
    }
    Ok(())
}

/// High-level reassembled WebSocket message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsMessage {
    /// Complete UTF-8 text message (may have been reassembled from multiple fragments).
    Text(String),
    /// Complete binary message.
    Binary(Vec<u8>),
    /// Ping control frame payload.
    Ping(Vec<u8>),
    /// Pong control frame payload.
    Pong(Vec<u8>),
    /// Close control frame with optional status code and UTF-8 reason.
    Close(Option<WsCloseCode>, String),
}

/// Stateful RFC 6455 §5.4 fragmented message reassembler.
///
/// Control frames (`Ping`, `Pong`, `Close`) may be injected in the middle of a fragmented
/// data message per RFC 6455 §5.4 and are yielded immediately without disrupting the
/// in-progress fragment buffer.
#[derive(Debug, Clone)]
pub struct WsFragmentAssembler {
    max_message_size: usize,
    active_opcode: Option<WsOpcode>,
    buffer: Vec<u8>,
}

impl Default for WsFragmentAssembler {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_MESSAGE_SIZE)
    }
}

impl WsFragmentAssembler {
    /// Creates a new fragment assembler with the specified maximum message size in bytes.
    pub fn new(max_message_size: usize) -> Self {
        Self {
            max_message_size,
            active_opcode: None,
            buffer: Vec::new(),
        }
    }

    /// Returns `true` if a fragmented data message is currently being accumulated.
    pub fn is_in_progress(&self) -> bool {
        self.active_opcode.is_some()
    }

    /// Feeds one decoded [`WsFrame`] into the assembler.
    ///
    /// Returns `Ok(Some(msg))` when a control frame or final data fragment completes a message,
    /// or `Ok(None)` when more continuation fragments are expected.
    pub fn push_frame(&mut self, frame: WsFrame) -> Result<Option<WsMessage>, WsFrameError> {
        match frame.opcode {
            WsOpcode::Ping => Ok(Some(WsMessage::Ping(frame.payload))),
            WsOpcode::Pong => Ok(Some(WsMessage::Pong(frame.payload))),
            WsOpcode::Close => {
                let (code, reason) = frame.parse_close_payload()?;
                Ok(Some(WsMessage::Close(code, reason)))
            }
            WsOpcode::Text | WsOpcode::Binary => {
                if self.active_opcode.is_some() {
                    return Err(WsFrameError::InterleavedDataFrame);
                }
                if frame.fin {
                    if frame.opcode == WsOpcode::Text {
                        let text = String::from_utf8(frame.payload)
                            .map_err(|_| WsFrameError::InvalidUtf8)?;
                        Ok(Some(WsMessage::Text(text)))
                    } else {
                        Ok(Some(WsMessage::Binary(frame.payload)))
                    }
                } else {
                    if frame.payload.len() > self.max_message_size {
                        return Err(WsFrameError::MessageTooLarge {
                            size: frame.payload.len(),
                            limit: self.max_message_size,
                        });
                    }
                    self.active_opcode = Some(frame.opcode);
                    self.buffer.clear();
                    self.buffer.extend_from_slice(&frame.payload);
                    Ok(None)
                }
            }
            WsOpcode::Continuation => {
                let Some(op) = self.active_opcode else {
                    return Err(WsFrameError::UnexpectedContinuation);
                };
                let new_size = self.buffer.len().saturating_add(frame.payload.len());
                if new_size > self.max_message_size {
                    self.active_opcode = None;
                    self.buffer.clear();
                    return Err(WsFrameError::MessageTooLarge {
                        size: new_size,
                        limit: self.max_message_size,
                    });
                }
                self.buffer.extend_from_slice(&frame.payload);
                if frame.fin {
                    self.active_opcode = None;
                    let data = std::mem::take(&mut self.buffer);
                    if op == WsOpcode::Text {
                        let text = String::from_utf8(data).map_err(|_| WsFrameError::InvalidUtf8)?;
                        Ok(Some(WsMessage::Text(text)))
                    } else {
                        Ok(Some(WsMessage::Binary(data)))
                    }
                } else {
                    Ok(None)
                }
            }
        }
    }
}

/// Active RFC 6455 WebSocket connection over any `Read + Write` stream.
pub struct WsConnection<S> {
    stream: S,
    is_server: bool,
    max_message_size: usize,
    assembler: WsFragmentAssembler,
    closed: bool,
}

impl<S: Read + Write> WsConnection<S> {
    /// Wraps a stream as a server-side WebSocket connection (expects masked client frames).
    pub fn new_server(stream: S, max_message_size: usize) -> Self {
        Self {
            stream,
            is_server: true,
            max_message_size,
            assembler: WsFragmentAssembler::new(max_message_size),
            closed: false,
        }
    }

    /// Wraps a stream as a client-side WebSocket connection (expects unmasked server frames).
    pub fn new_client(stream: S, max_message_size: usize) -> Self {
        Self {
            stream,
            is_server: false,
            max_message_size,
            assembler: WsFragmentAssembler::new(max_message_size),
            closed: false,
        }
    }

    /// Returns `true` if a Close handshake has completed or been initiated.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Sends a single WebSocket frame over the stream.
    pub fn send_frame(&mut self, frame: &WsFrame) -> io::Result<()> {
        let encoded = frame.encode();
        self.stream.write_all(&encoded)?;
        self.stream.flush()
    }

    /// Sends a UTF-8 Text message (unmasked for server, masked for client).
    pub fn send_text(&mut self, text: impl Into<String>) -> io::Result<()> {
        let mut frame = WsFrame::text(text);
        if !self.is_server {
            frame.mask = Some([0x37, 0xFA, 0x21, 0x3D]);
        }
        self.send_frame(&frame)
    }

    /// Sends a Binary message.
    pub fn send_binary(&mut self, data: impl Into<Vec<u8>>) -> io::Result<()> {
        let mut frame = WsFrame::binary(data);
        if !self.is_server {
            frame.mask = Some([0x12, 0x34, 0x56, 0x78]);
        }
        self.send_frame(&frame)
    }

    /// Sends a Pong control frame echoing `payload`.
    pub fn send_pong(&mut self, payload: Vec<u8>) -> io::Result<()> {
        let mut frame = WsFrame::pong(payload);
        if !self.is_server {
            frame.mask = Some([0xAA, 0xBB, 0xCC, 0xDD]);
        }
        self.send_frame(&frame)
    }

    /// Sends a Close control frame and marks the connection closed.
    pub fn send_close(&mut self, code: WsCloseCode, reason: &str) -> io::Result<()> {
        self.closed = true;
        let mut frame = WsFrame::close(code, reason);
        if !self.is_server {
            frame.mask = Some([0xDE, 0xAD, 0xBE, 0xEF]);
        }
        self.send_frame(&frame)
    }

    /// Reads the next complete [`WsMessage`], automatically replying to `Ping` with `Pong`
    /// and echoing `Close` frames per RFC 6455 §5.5.
    pub fn read_message(&mut self) -> Result<WsMessage, WsFrameError> {
        loop {
            let frame = WsFrame::read_from(
                &mut self.stream,
                self.is_server,
                self.max_message_size,
            )?;
            if let Some(msg) = self.assembler.push_frame(frame)? {
                match &msg {
                    WsMessage::Ping(payload) => {
                        let _ = self.send_pong(payload.clone());
                        return Ok(msg);
                    }
                    WsMessage::Close(code, reason) => {
                        if !self.closed {
                            let reply_code = code.unwrap_or(WsCloseCode::Normal);
                            let _ = self.send_close(reply_code, reason);
                        }
                        self.closed = true;
                        return Ok(msg);
                    }
                    _ => return Ok(msg),
                }
            }
        }
    }

    /// Consumes the wrapper and returns the inner stream.
    pub fn into_inner(self) -> S {
        self.stream
    }
}

// ============================================================================
// DevTools Discovery Endpoints & Loopback TCP Server
// ============================================================================

/// Metadata describing an inspectable browser page/worker target exposed at `/json/list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevToolsTarget {
    /// Unique target identifier (used in `/devtools/page/{id}`).
    pub id: String,
    /// Target type (`"page"`, `"iframe"`, `"service_worker"`, `"worker"`).
    pub target_type: String,
    /// Page title shown in DevTools target picker.
    pub title: String,
    /// Current document URL.
    pub url: String,
    /// Optional human-readable description.
    pub description: String,
    /// Optional favicon URL.
    pub favicon_url: Option<String>,
}

impl DevToolsTarget {
    /// Creates a standard `"page"` target descriptor.
    pub fn page(
        id: impl Into<String>,
        title: impl Into<String>,
        url: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            target_type: "page".to_string(),
            title: title.into(),
            url: url.into(),
            description: String::new(),
            favicon_url: None,
        }
    }

    /// Serializes this target into the Chrome/CDP `/json/list` JSON schema.
    pub fn to_json(&self, host_port: &str) -> JsonValue {
        let ws_url = format!("ws://{host_port}/devtools/page/{}", self.id);
        let frontend_url = format!("/inspector.html?ws={host_port}/devtools/page/{}", self.id);
        JsonObjectBuilder::with_capacity(8)
            .field("description", self.description.as_str())
            .field("devtoolsFrontendUrl", frontend_url)
            .opt_field("faviconUrl", self.favicon_url.as_deref())
            .field("id", self.id.as_str())
            .field("title", self.title.as_str())
            .field("type", self.target_type.as_str())
            .field("url", self.url.as_str())
            .field("webSocketDebuggerUrl", ws_url)
            .build()
    }
}

/// Configuration for [`DevToolsServer`].
#[derive(Debug, Clone)]
pub struct DevToolsServerConfig {
    /// Bind address; MUST be loopback (`127.0.0.1` or `::1`). Port `0` selects an ephemeral port.
    pub bind_addr: SocketAddr,
    /// Browser version string reported by `/json/version`.
    pub browser_name: String,
    /// DevTools Protocol version string (e.g. `"1.3"`).
    pub protocol_version: String,
    /// User-Agent string reported by `/json/version`.
    pub user_agent: String,
    /// JS engine version string reported by `/json/version`.
    pub js_version: String,
    /// Maximum incoming WebSocket message size in bytes.
    pub max_message_size: usize,
    /// Read timeout applied to accepted client sockets.
    pub read_timeout: Option<Duration>,
}

impl Default for DevToolsServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9222),
            browser_name: "Nirvana/1.0.0".to_string(),
            protocol_version: "1.3".to_string(),
            user_agent: "Mozilla/5.0 (NirvanaBrowserEngine) AppleWebKit/537.36 Nirvana/1.0.0"
                .to_string(),
            js_version: "NirvanaJS/1.0".to_string(),
            max_message_size: DEFAULT_MAX_MESSAGE_SIZE,
            read_timeout: Some(Duration::from_secs(5)),
        }
    }
}

impl DevToolsServerConfig {
    /// Creates a loopback config bound to `127.0.0.1:port` (use `0` for ephemeral port).
    pub fn loopback(port: u16) -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            ..Self::default()
        }
    }
}

/// Result of handling a single HTTP request on the DevTools discovery/upgrade server.
#[derive(Debug)]
pub enum DispatchOutcome {
    /// Sent a normal HTTP response (e.g. `/json/version`, `/json/list`, `/inspector.html`, or error).
    HttpResponse(HttpResponse),
    /// Completed a WebSocket upgrade handshake (`101 Switching Protocols`) for the target path.
    Upgraded {
        /// Upgrade response that was written to the client.
        response: HttpResponse,
        /// Target ID extracted from `/devtools/page/{id}` (if any).
        target_id: Option<String>,
    },
}

/// Sovereign loopback-only DevTools HTTP discovery & RFC 6455 WebSocket server.
pub struct DevToolsServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    config: DevToolsServerConfig,
    targets: Arc<Mutex<Vec<DevToolsTarget>>>,
    inspector_html: Arc<Mutex<String>>,
    shutdown: Arc<AtomicBool>,
}

impl DevToolsServer {
    /// Binds a new DevTools server strictly on a loopback address (`127.0.0.1` or `::1`).
    ///
    /// Returns [`io::ErrorKind::PermissionDenied`] if `config.bind_addr` is not loopback.
    pub fn bind(config: DevToolsServerConfig) -> io::Result<Self> {
        validate_loopback_addr(config.bind_addr)
            .map_err(|err| io::Error::new(io::ErrorKind::PermissionDenied, err.to_string()))?;

        let listener = TcpListener::bind(config.bind_addr)?;
        let local_addr = listener.local_addr()?;

        let default_target = DevToolsTarget::page(
            "nirvana-main-page",
            "Nirvana Browser",
            "about:blank",
        );

        Ok(Self {
            listener,
            local_addr,
            config,
            targets: Arc::new(Mutex::new(vec![default_target])),
            inspector_html: Arc::new(Mutex::new(default_inspector_stub_html())),
            shutdown: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Returns the actual bound loopback `SocketAddr` (useful when bound to port `0`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the `host:port` string for constructing discovery URLs.
    pub fn host_port(&self) -> String {
        format!("{}:{}", self.local_addr.ip(), self.local_addr.port())
    }

    /// Replaces the list of inspectable targets exposed at `/json/list`.
    pub fn set_targets(&self, new_targets: Vec<DevToolsTarget>) {
        if let Ok(mut guard) = self.targets.lock() {
            *guard = new_targets;
        }
    }

    /// Adds or updates a target descriptor by `id`.
    pub fn upsert_target(&self, target: DevToolsTarget) {
        if let Ok(mut guard) = self.targets.lock() {
            if let Some(existing) = guard.iter_mut().find(|t| t.id == target.id) {
                *existing = target;
            } else {
                guard.push(target);
            }
        }
    }

    /// Removes a target descriptor by `id`.
    pub fn remove_target(&self, id: &str) -> bool {
        if let Ok(mut guard) = self.targets.lock()
            && let Some(pos) = guard.iter().position(|t| t.id == id)
        {
            guard.remove(pos);
            return true;
        }
        false
    }

    /// Sets the self-contained HTML served at `/` and `/inspector.html`.
    pub fn set_inspector_html(&self, html: impl Into<String>) {
        if let Ok(mut guard) = self.inspector_html.lock() {
            *guard = html.into();
        }
    }

    /// Signals the server to stop accepting new connections.
    pub fn stop(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }

    /// Returns `true` if `stop()` has been called.
    pub fn is_stopped(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }

    /// Builds the `/json/version` JSON payload.
    pub fn version_json(&self) -> JsonValue {
        let host_port = self.host_port();
        JsonObjectBuilder::with_capacity(6)
            .field("Browser", self.config.browser_name.as_str())
            .field("Protocol-Version", self.config.protocol_version.as_str())
            .field("User-Agent", self.config.user_agent.as_str())
            .field("V8-Version", self.config.js_version.as_str())
            .field("WebKit-Version", "537.36 (NirvanaEngine)")
            .field(
                "webSocketDebuggerUrl",
                format!("ws://{host_port}/devtools/browser"),
            )
            .build()
    }

    /// Builds the `/json/list` JSON array payload.
    pub fn list_json(&self) -> JsonValue {
        let host_port = self.host_port();
        let mut arr = JsonArrayBuilder::new();
        if let Ok(guard) = self.targets.lock() {
            for target in guard.iter() {
                arr.push_item(target.to_json(&host_port));
            }
        }
        arr.build()
    }

    /// Builds the `/json/protocol` summary JSON payload listing supported domains.
    pub fn protocol_json(&self) -> JsonValue {
        let domains = ["DOM", "CSS", "Runtime", "Console", "Network", "Performance", "Profiler"];
        let mut arr = JsonArrayBuilder::with_capacity(domains.len());
        for domain in domains {
            arr.push_item(JsonObjectBuilder::new().field("domain", domain).build());
        }
        JsonObjectBuilder::new()
            .field(
                "version",
                JsonObjectBuilder::new()
                    .field("major", "1")
                    .field("minor", "3")
                    .build(),
            )
            .field("domains", arr.build())
            .build()
    }

    /// Evaluates an incoming HTTP request against the security guard, discovery endpoints,
    /// and RFC 6455 upgrade handshake.
    pub fn route_http_request(&self, req: &HttpRequest) -> DispatchOutcome {
        // Enforce Host header loopback check to stop DNS rebinding attacks.
        if let Some(host) = req.header("host") {
            if let Err(err) = validate_host_header(host) {
                return DispatchOutcome::HttpResponse(HttpResponse::error(
                    403,
                    "Forbidden",
                    &err.to_string(),
                ));
            }
        } else {
            return DispatchOutcome::HttpResponse(HttpResponse::error(
                400,
                "Bad Request",
                "missing Host header",
            ));
        }

        if req.is_websocket_upgrade() {
            let key = req.header("sec-websocket-key").unwrap_or("");
            let target_id = req
                .path
                .strip_prefix("/devtools/page/")
                .map(str::to_string);
            return DispatchOutcome::Upgraded {
                response: HttpResponse::websocket_upgrade(key),
                target_id,
            };
        }

        match req.path.as_str() {
            "/json/version" => DispatchOutcome::HttpResponse(HttpResponse::json(&self.version_json())),
            "/json/list" | "/json" => {
                DispatchOutcome::HttpResponse(HttpResponse::json(&self.list_json()))
            }
            "/json/protocol" => {
                DispatchOutcome::HttpResponse(HttpResponse::json(&self.protocol_json()))
            }
            "/" | "/inspector.html" => {
                let html = self
                    .inspector_html
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| default_inspector_stub_html());
                DispatchOutcome::HttpResponse(HttpResponse::html(html))
            }
            path if path.starts_with("/json/close/") => {
                let id = &path["/json/close/".len()..];
                if self.remove_target(id) {
                    DispatchOutcome::HttpResponse(
                        HttpResponse::new(200, "OK")
                            .with_header("Content-Type", "text/plain; charset=UTF-8")
                            .with_body(b"Target is closing".to_vec()),
                    )
                } else {
                    DispatchOutcome::HttpResponse(HttpResponse::error(
                        404,
                        "Not Found",
                        "No such target id",
                    ))
                }
            }
            path if path.starts_with("/json/activate/") => {
                let id = &path["/json/activate/".len()..];
                let exists = self
                    .targets
                    .lock()
                    .map(|g| g.iter().any(|t| t.id == id))
                    .unwrap_or(false);
                if exists {
                    DispatchOutcome::HttpResponse(
                        HttpResponse::new(200, "OK")
                            .with_header("Content-Type", "text/plain; charset=UTF-8")
                            .with_body(b"Target activated".to_vec()),
                    )
                } else {
                    DispatchOutcome::HttpResponse(HttpResponse::error(
                        404,
                        "Not Found",
                        "No such target id",
                    ))
                }
            }
            _ => DispatchOutcome::HttpResponse(HttpResponse::error(
                404,
                "Not Found",
                "Unknown DevTools endpoint",
            )),
        }
    }

    /// Accepts and handles a single TCP connection synchronously.
    ///
    /// For HTTP discovery endpoints, writes the HTTP response and closes.
    /// For WebSocket upgrade requests, runs `on_message` for each incoming Text message
    /// until the client closes or disconnects, sending back any `Some(reply)` text returned.
    pub fn accept_one<F>(&self, mut on_message: F) -> io::Result<()>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let (mut stream, peer_addr) = self.listener.accept()?;
        if !peer_addr.ip().is_loopback() {
            let err = SecurityError::NonLoopbackPeer(peer_addr);
            let _ = HttpResponse::error(403, "Forbidden", &err.to_string()).write_to(&mut stream);
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, err.to_string()));
        }
        if let Some(timeout) = self.config.read_timeout {
            let _ = stream.set_read_timeout(Some(timeout));
        }

        self.handle_stream(stream, &mut on_message)
    }

    /// Handles an already-connected stream (HTTP discovery or WebSocket session).
    pub fn handle_stream<F>(&self, mut stream: TcpStream, on_message: &mut F) -> io::Result<()>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let req = match HttpRequest::read_from(&mut stream) {
            Ok(req) => req,
            Err(HttpParseError::Incomplete) => return Ok(()),
            Err(err) => {
                let _ = HttpResponse::error(400, "Bad Request", &err.to_string())
                    .write_to(&mut stream);
                return Ok(());
            }
        };

        match self.route_http_request(&req) {
            DispatchOutcome::HttpResponse(resp) => {
                resp.write_to(&mut stream)?;
                Ok(())
            }
            DispatchOutcome::Upgraded { response, .. } => {
                response.write_to(&mut stream)?;
                let mut conn = WsConnection::new_server(stream, self.config.max_message_size);
                loop {
                    if self.is_stopped() || conn.is_closed() {
                        break;
                    }
                    match conn.read_message() {
                        Ok(WsMessage::Text(text)) => {
                            if let Some(reply) = on_message(&text) {
                                conn.send_text(reply)?;
                            }
                        }
                        Ok(WsMessage::Binary(_)) => {}
                        Ok(WsMessage::Ping(_) | WsMessage::Pong(_)) => {}
                        Ok(WsMessage::Close(_, _)) => break,
                        Err(WsFrameError::UnexpectedEof) => break,
                        Err(WsFrameError::MessageTooLarge { .. }) => {
                            let _ = conn.send_close(WsCloseCode::MessageTooBig, "message too large");
                            break;
                        }
                        Err(WsFrameError::InvalidUtf8) => {
                            let _ = conn.send_close(WsCloseCode::InvalidPayload, "invalid UTF-8");
                            break;
                        }
                        Err(_) => {
                            let _ = conn.send_close(WsCloseCode::ProtocolError, "protocol error");
                            break;
                        }
                    }
                }
                Ok(())
            }
        }
    }
}

fn default_inspector_stub_html() -> String {
    "<!doctype html><html><head><meta charset=\"utf-8\"><title>Nirvana DevTools</title></head>\
     <body><h1>Nirvana DevTools Server</h1><p>Use InspectorViewModel::generate_inspector_html() \
     to mount the full interactive Inspector UI.</p></body></html>"
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            use fmt::Write as _;
            let _ = write!(out, "{b:02x}");
        }
        out
    }

    #[test]
    fn sha1_matches_fips_180_4_test_vectors() {
        assert_eq!(
            hex(&Sha1::digest(b"")),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        assert_eq!(
            hex(&Sha1::digest(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(&Sha1::digest(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");

        assert_eq!(base64_decode("Zm9vYmFy").unwrap(), b"foobar");
        assert_eq!(base64_decode("Zm9vYg==").unwrap(), b"foob");
        assert_eq!(base64_decode("Zg==").unwrap(), b"f");
        assert!(base64_decode("bad!").is_err());
    }

    #[test]
    fn rfc6455_websocket_accept_test_vector() {
        // RFC 6455 §1.3 canonical test vector
        assert_eq!(
            compute_websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn loopback_and_host_security_guards() {
        assert!(validate_loopback_addr("127.0.0.1:9222".parse().unwrap()).is_ok());
        assert!(validate_loopback_addr("[::1]:9222".parse().unwrap()).is_ok());
        assert!(validate_loopback_addr("0.0.0.0:9222".parse().unwrap()).is_err());
        assert!(validate_loopback_addr("192.168.1.10:9222".parse().unwrap()).is_err());

        assert!(validate_host_header("127.0.0.1:9222").is_ok());
        assert!(validate_host_header("localhost:9222").is_ok());
        assert!(validate_host_header("[::1]:9222").is_ok());
        assert!(validate_host_header("evil.example.com:9222").is_err());
        assert!(validate_host_header("192.168.0.5:9222").is_err());
    }

    #[test]
    fn frame_codec_handles_small_medium_large_and_masked_frames() {
        // Small masked client frame
        let small = WsFrame::text("hello").with_mask([0x37, 0xFA, 0x21, 0x3D]);
        let wire = small.encode();
        let (decoded, consumed) = WsFrame::decode_from_slice(&wire, true, 1024).unwrap();
        assert_eq!(consumed, wire.len());
        assert_eq!(decoded.payload, b"hello");

        // Reject unmasked client frame when require_masked = true
        let unmasked = WsFrame::text("hello");
        let wire_unmasked = unmasked.encode();
        assert_eq!(
            WsFrame::decode_from_slice(&wire_unmasked, true, 1024).unwrap_err(),
            WsFrameError::UnmaskedClientFrame
        );

        // 16-bit extended length (len = 300)
        let med_payload = vec![b'A'; 300];
        let med = WsFrame::binary(med_payload.clone()).with_mask([1, 2, 3, 4]);
        let med_wire = med.encode();
        let (med_dec, _) = WsFrame::decode_from_slice(&med_wire, true, 4096).unwrap();
        assert_eq!(med_dec.payload, med_payload);

        // 64-bit extended length (len = 70_000)
        let big_payload = vec![b'Z'; 70_000];
        let big = WsFrame::binary(big_payload.clone());
        let big_wire = big.encode();
        let (big_dec, _) = WsFrame::decode_from_slice(&big_wire, false, 100_000).unwrap();
        assert_eq!(big_dec.payload, big_payload);
    }

    #[test]
    fn fragment_reassembler_handles_interleaved_ping_and_close() {
        let mut asm = WsFragmentAssembler::new(4096);
        let f1 = WsFrame {
            fin: false,
            opcode: WsOpcode::Text,
            mask: None,
            payload: b"Hel".to_vec(),
        };
        let ping = WsFrame::ping(b"hb".to_vec());
        let f2 = WsFrame {
            fin: true,
            opcode: WsOpcode::Continuation,
            mask: None,
            payload: b"lo!".to_vec(),
        };

        assert_eq!(asm.push_frame(f1).unwrap(), None);
        assert!(asm.is_in_progress());
        assert_eq!(asm.push_frame(ping).unwrap(), Some(WsMessage::Ping(b"hb".to_vec())));
        assert!(asm.is_in_progress());
        assert_eq!(
            asm.push_frame(f2).unwrap(),
            Some(WsMessage::Text("Hello!".to_string()))
        );
        assert!(!asm.is_in_progress());
    }

    #[test]
    fn live_loopback_http_discovery_and_websocket_roundtrip() {
        let server = DevToolsServer::bind(DevToolsServerConfig::loopback(0)).unwrap();
        let addr = server.local_addr();

        // Test HTTP /json/version on a background thread.
        let handle = std::thread::spawn(move || {
            server
                .accept_one(|msg| Some(format!("echo:{msg}")))
                .unwrap();
            server
                .accept_one(|msg| Some(format!("rpc:{msg}")))
                .unwrap();
        });

        // 1. HTTP /json/version
        let mut client1 = TcpStream::connect(addr).unwrap();
        let req = format!(
            "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            addr.port()
        );
        client1.write_all(req.as_bytes()).unwrap();
        let mut resp_bytes = Vec::new();
        client1.read_to_end(&mut resp_bytes).unwrap();
        let resp_str = String::from_utf8(resp_bytes).unwrap();
        assert!(resp_str.contains("200 OK"));
        assert!(resp_str.contains("Nirvana/1.0.0"));

        // 2. WebSocket upgrade + masked text frame + close
        let mut client2 = TcpStream::connect(addr).unwrap();
        let ws_req = format!(
            "GET /devtools/page/nirvana-main-page HTTP/1.1\r\n\
             Host: 127.0.0.1:{}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n",
            addr.port()
        );
        client2.write_all(ws_req.as_bytes()).unwrap();

        let mut header_buf = Vec::new();
        let mut b = [0u8; 1];
        while !header_buf.ends_with(b"\r\n\r\n") {
            client2.read_exact(&mut b).unwrap();
            header_buf.push(b[0]);
        }
        let header_str = String::from_utf8(header_buf).unwrap();
        assert!(header_str.contains("101 Switching Protocols"));
        assert!(header_str.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));

        let mut ws_client = WsConnection::new_client(client2, 1024 * 1024);
        ws_client.send_text("{\"id\":1}").unwrap();
        let reply = ws_client.read_message().unwrap();
        assert_eq!(reply, WsMessage::Text("rpc:{\"id\":1}".to_string()));
        ws_client.send_close(WsCloseCode::Normal, "bye").unwrap();

        handle.join().unwrap();
    }
}
