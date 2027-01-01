//! WebSocket client (RFC 6455) on top of our own transport stack.
//!
//! The handshake rides the same `Stream` machinery as HTTP/1.1 (plain TCP or rustls for
//! `wss:`), and the frame codec below is ours: client frames are masked, incoming
//! fragmentation is reassembled, control frames are answered inline, and the close
//! handshake follows the spec's code/reason rules. Everything is bounded: a handshake
//! head is capped and a single message is capped so a hostile peer cannot balloon memory.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::tls;
use crate::tls::Stream;

/// Largest inbound message (after reassembly): matches the fetch body cap.
pub const MAX_WS_MESSAGE: usize = 16 * 1024 * 1024;
/// Largest handshake head we accept before giving up.
const MAX_HANDSHAKE_HEAD: usize = 32 * 1024;
/// RFC 6455 magic GUID appended to the client key for `Sec-WebSocket-Accept`.
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// A parsed `ws://` / `wss://` endpoint. Parsed by hand because the generic URL parser
/// does not need to know about WebSocket schemes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsUrl {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    /// Request path with query, always starting with `/`.
    pub path: String,
}

impl WsUrl {
    /// `host[:port]` for the `Host:` header and the synthetic gate URL.
    pub fn host_with_port(&self) -> String {
        let default = if self.secure { 443 } else { 80 };
        if self.port == default {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// Parses `ws://host[:port]/path?query` or `wss://…`. Rejects anything else.
pub fn parse_ws_url(url: &str) -> Result<WsUrl, String> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("wss://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("ws://") {
        (false, r)
    } else {
        return Err(format!("not a WebSocket URL: {url}"));
    };
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err("WebSocket URL has no host".to_string());
    }
    let (host, port) = match authority.rsplit_once(':') {
        // Split is valid when the host part is a bracketed IPv6 literal or a plain host.
        // A bare IPv6 address like `::1` has no port, so it stays whole.
        Some((h, p)) if h.contains(']') || !h.contains(':') => match p.parse::<u16>() {
            Ok(p) if p > 0 => (h.to_ascii_lowercase(), p),
            _ => return Err(format!("bad port in WebSocket URL: {authority}")),
        },
        _ => (authority.to_ascii_lowercase(), if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err("WebSocket URL has no host".to_string());
    }
    let mut path = path.to_string();
    if let Some(frag) = path.find('#') {
        path.truncate(frag);
    }
    if path.is_empty() || !path.starts_with('/') {
        path.insert(0, '/');
    }
    Ok(WsUrl { secure, host, port, path })
}

// ---------------------------------------------------------------- crypto-lite

/// SHA-1 (RFC 3174). Only used for the handshake accept key, where the spec mandates it.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let ml = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&ml.to_be_bytes());

    let mut w = [0u32; 80];
    let (chunks, _) = msg.as_chunks::<64>();
    for chunk in chunks {
        let (words, _) = chunk.as_chunks::<4>();
        for (i, word) in words.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let (chunks, _) = data.as_chunks::<3>();
    for chunk in chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | chunk[2] as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(B64[(n >> 6) as usize & 63] as char);
        out.push(B64[n as usize & 63] as char);
    }
    match data.len() % 3 {
        1 => {
            let n = (data[data.len() - 1] as u32) << 16;
            out.push(B64[(n >> 18) as usize & 63] as char);
            out.push(B64[(n >> 12) as usize & 63] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((data[data.len() - 2] as u32) << 16) | ((data[data.len() - 1] as u32) << 8);
            out.push(B64[(n >> 18) as usize & 63] as char);
            out.push(B64[(n >> 12) as usize & 63] as char);
            out.push(B64[(n >> 6) as usize & 63] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

pub fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    let mut acc: u32 = 0;
    let mut bits = 0usize;
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    for c in s.chars() {
        if c.is_whitespace() || c == '=' {
            continue;
        }
        let v = B64.iter().position(|&b| b as char == c)
            .ok_or_else(|| format!("invalid base64 character {c:?}"))? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

/// `Sec-WebSocket-Accept` value for a client `Sec-WebSocket-Key`.
pub fn accept_key(client_key: &str) -> String {
    base64_encode(&sha1(format!("{client_key}{WS_GUID}").as_bytes()))
}

// ---------------------------------------------------------------- frames

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opcode {
    Continuation = 0,
    Text = 1,
    Binary = 2,
    Close = 8,
    Ping = 9,
    Pong = 10,
}

impl Opcode {
    fn from_byte(b: u8) -> Option<Opcode> {
        Some(match b {
            0 => Opcode::Continuation,
            1 => Opcode::Text,
            2 => Opcode::Binary,
            8 => Opcode::Close,
            9 => Opcode::Ping,
            10 => Opcode::Pong,
            _ => return None,
        })
    }
}

fn rng_seed() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E3779B97F4A7C15);
    nanos ^ (std::ptr::from_ref(&nanos) as u64).rotate_left(17) ^ 0xA5A5A5A5A5A5A5A5
}

fn next_random(state: &mut u64) -> u32 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    ((*state).wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u32
}

/// Serialises one client frame with a fresh random mask, ready to write on the wire.
pub fn encode_client_frame(op: Opcode, payload: &[u8], rng: &mut u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | op as u8);
    let mask_bit = 0x80u8;
    if payload.len() < 126 {
        out.push(mask_bit | payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        out.push(mask_bit | 126);
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        out.push(mask_bit | 127);
        out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    let key = [
        next_random(rng) as u8,
        (next_random(rng) >> 8) as u8,
        (next_random(rng) >> 16) as u8,
        (next_random(rng) >> 24) as u8,
    ];
    out.extend_from_slice(&key);
    for (i, b) in payload.iter().enumerate() {
        out.push(b ^ key[i % 4]);
    }
    out
}

/// An incoming data message (control frames never surface here).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    Text(String),
    Binary(Vec<u8>),
}

/// Why `read_message` did not produce a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsError {
    /// No complete message within the read timeout; keep calling.
    WouldBlock,
    /// The peer closed (or we closed and the peer confirmed). `(code, reason, was_clean)`.
    Closed(u16, String, bool),
    Io(String),
    Protocol(String),
    TooBig,
}

/// One established WebSocket connection. The owner is a single background thread.
pub struct WsClient {
    stream: Stream,
    buf: Vec<u8>,
    /// Mask RNG carried between frames so keys never repeat within a socket.
    rng: u64,
}

impl WsClient {
    /// Opens the TCP/TLS transport and performs the upgrade handshake.
    pub fn connect(
        url: &WsUrl,
        protocols: &[String],
        extra_headers: &[(String, String)],
        connect_timeout: Duration,
        handshake_timeout: Duration,
    ) -> Result<(WsClient, Option<String>), String> {
        let deadline = Instant::now() + handshake_timeout;
        let tcp = dial(&url.host, url.port, connect_timeout, deadline)?;
        // offer_h2=false: a WebSocket upgrade is always spoken over HTTP/1.1 framing.
        let stream = if url.secure {
            tls::connect(&url.host, tcp, false)?.0
        } else {
            Stream::Plain(tcp)
        };
        let mut client = WsClient { stream, buf: Vec::new(), rng: rng_seed() };

        let mut key_bytes = [0u8; 16];
        for chunk in key_bytes.chunks_mut(4) {
            let v = next_random(&mut client.rng);
            for (i, b) in chunk.iter_mut().enumerate() {
                *b = (v >> (i * 8)) as u8;
            }
        }
        let key = base64_encode(&key_bytes);

        let mut req = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n",
            url.path,
            url.host_with_port(),
            key
        );
        if !protocols.is_empty() {
            req.push_str(&format!("Sec-WebSocket-Protocol: {}\r\n", protocols.join(", ")));
        }
        for (k, v) in extra_headers {
            if !k.is_empty()
                && !v.contains('\r')
                && !v.contains('\n')
                && k.chars().all(|c| c.is_ascii_graphic())
            {
                req.push_str(&format!("{k}: {v}\r\n"));
            }
        }
        req.push_str("\r\n");
        client.stream.write_all(req.as_bytes()).map_err(|e| format!("handshake write: {e}"))?;
        client.stream.flush().map_err(|e| format!("handshake write: {e}"))?;

        // Read the response head.
        let head_end = loop {
            if let Some(i) = client.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            if client.buf.len() > MAX_HANDSHAKE_HEAD {
                return Err("handshake head too large".to_string());
            }
            if Instant::now() >= deadline {
                return Err("handshake timed out".to_string());
            }
            let _ = client.stream.set_read_timeout(Duration::from_millis(500));
            let mut chunk = [0u8; 4096];
            match client.stream.read(&mut chunk) {
                Ok(0) => return Err("connection closed during handshake".to_string()),
                Ok(n) => client.buf.extend_from_slice(&chunk[..n]),
                Err(e) if !crate::tls::is_timeout(&e) => {
                    return Err(format!("handshake read: {e}"))
                }
                Err(_) => continue,
            }
        };
        let head = String::from_utf8_lossy(&client.buf[..head_end]).into_owned();
        client.buf.drain(..head_end);

        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or_default();
        let mut parts = status_line.split(' ');
        let version = parts.next().unwrap_or_default();
        let status = parts.next().unwrap_or_default();
        if !version.starts_with("HTTP/1.") {
            return Err(format!("bad handshake status line: {status_line}"));
        }
        if status != "101" {
            return Err(format!("handshake refused (HTTP {status})"));
        }
        let mut upgrade_ok = false;
        let mut accept_ok = false;
        let mut chosen_protocol: Option<String> = None;
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let Some((k, v)) = line.split_once(':') else { continue };
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            match k.as_str() {
                "upgrade" => upgrade_ok |= v.eq_ignore_ascii_case("websocket"),
                "sec-websocket-accept" => accept_ok |= v == accept_key(&key),
                "sec-websocket-protocol" if protocols.iter().any(|p| p == v) => {
                    chosen_protocol = Some(v.to_string());
                }
                _ => {}
            }
        }
        if !upgrade_ok {
            return Err("handshake missing Upgrade: websocket".to_string());
        }
        if !accept_ok {
            return Err("handshake accept key mismatch".to_string());
        }
        let _ = client.stream.set_read_timeout(Duration::from_millis(25));
        Ok((client, chosen_protocol))
    }

    fn write_frame(&mut self, op: Opcode, payload: &[u8]) -> std::io::Result<()> {
        let frame = encode_client_frame(op, payload, &mut self.rng);
        self.stream.write_all(&frame)?;
        self.stream.flush()
    }

    /// Sends a text message (payload must already be UTF-8).
    pub fn send_text(&mut self, s: &str) -> std::io::Result<()> {
        self.write_frame(Opcode::Text, s.as_bytes())
    }

    /// Sends a binary message.
    pub fn send_binary(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.write_frame(Opcode::Binary, b)
    }

    /// Writes a caller-serialised frame (used for frames queued from another thread).
    pub fn send_raw(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.stream.write_all(bytes)?;
        self.stream.flush()
    }

    pub fn send_ping(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.write_frame(Opcode::Ping, &b[..b.len().min(125)])
    }

    pub fn send_pong(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.write_frame(Opcode::Pong, &b[..b.len().min(125)])
    }

    pub fn send_close(&mut self, code: u16, reason: &str) -> std::io::Result<()> {
        let mut payload = Vec::with_capacity(2 + reason.len());
        payload.extend_from_slice(&code.to_be_bytes());
        payload.extend_from_slice(reason.as_bytes());
        self.write_frame(Opcode::Close, &payload[..payload.len().min(125)])
    }

    /// Adjusts the transport read timeout (the caller's polling cadence).
    pub fn set_read_timeout(&mut self, d: Duration) {
        let _ = self.stream.set_read_timeout(d);
    }

    /// Reads the next complete data message, answering control frames inline.
    ///
    /// Returns [`WsError::WouldBlock`] when nothing complete arrived in time. Close
    /// handshakes surface as [`WsError::Closed`]; a peer close is answered before returning.
    pub fn read_message(&mut self, max_len: usize) -> Result<Incoming, WsError> {
        let mut message_op: Option<Opcode> = None;
        let mut assembled: Vec<u8> = Vec::new();
        loop {
            match self.next_frame(max_len)? {
                FrameOutcome::NeedMore => return Err(WsError::WouldBlock),
                FrameOutcome::Control(ctrl, payload) => {
                    match ctrl {
                        Opcode::Ping => {
                            let _ = self.send_pong(&payload[..payload.len().min(125)]);
                        }
                        Opcode::Pong => {}
                        Opcode::Close => {
                            let (code, reason) = parse_close_payload(&payload);
                            let _ = self.send_close(code, "");
                            return Err(WsError::Closed(code, reason, true));
                        }
                        _ => return Err(WsError::Protocol("unexpected control opcode".into())),
                    }
                }
                FrameOutcome::Data(op, payload, fin) => {
                    if message_op.is_none() {
                        if op == Opcode::Continuation {
                            return Err(WsError::Protocol(
                                "continuation without a started message".into(),
                            ));
                        }
                        message_op = Some(op);
                    }
                    if assembled.len().saturating_add(payload.len()) > max_len {
                        let _ = self.send_close(1009, "message too big");
                        return Err(WsError::TooBig);
                    }
                    assembled.extend_from_slice(&payload);
                    if fin {
                        let op = message_op.take().unwrap_or(op);
                        return match op {
                            Opcode::Text => Ok(Incoming::Text(
                                String::from_utf8_lossy(&assembled).into_owned(),
                            )),
                            _ => Ok(Incoming::Binary(assembled)),
                        };
                    }
                }
            }
        }
    }

    /// Parses at most one frame from the buffer; `NeedMore` keeps what was read.
    fn next_frame(&mut self, max_len: usize) -> Result<FrameOutcome, WsError> {
        // Fill the buffer from the wire first.
        let mut chunk = [0u8; 16 * 1024];
        match self.stream.read(&mut chunk) {
            Ok(0) => {
                return Err(WsError::Closed(1006, "connection dropped".into(), false));
            }
            Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
            Err(e) if crate::tls::is_timeout(&e) => {}
            Err(e) => return Err(WsError::Io(e.to_string())),
        }
        if self.buf.len() < 2 {
            return Ok(FrameOutcome::NeedMore);
        }
        let b0 = self.buf[0];
        let fin = b0 & 0x80 != 0;
        let Some(op) = Opcode::from_byte(b0 & 0x0F) else {
            return Err(WsError::Protocol(format!("unknown opcode {}", b0 & 0x0F)));
        };
        let masked = self.buf[1] & 0x80 != 0;
        let mut len = (self.buf[1] & 0x7F) as usize;
        let mut header = 2usize;
        if len == 126 {
            if self.buf.len() < 4 {
                return Ok(FrameOutcome::NeedMore);
            }
            len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
            header = 4;
        } else if len == 127 {
            if self.buf.len() < 10 {
                return Ok(FrameOutcome::NeedMore);
            }
            let l = u64::from_be_bytes([
                self.buf[2], self.buf[3], self.buf[4], self.buf[5],
                self.buf[6], self.buf[7], self.buf[8], self.buf[9],
            ]);
            if l > max_len as u64 {
                let _ = self.send_close(1009, "message too big");
                return Err(WsError::TooBig);
            }
            len = l as usize;
            header = 10;
        }
        let mask = if masked {
            if self.buf.len() < header + 4 {
                return Ok(FrameOutcome::NeedMore);
            }
            let m = [
                self.buf[header],
                self.buf[header + 1],
                self.buf[header + 2],
                self.buf[header + 3],
            ];
            header += 4;
            Some(m)
        } else {
            None
        };
        if self.buf.len() < header + len {
            // Do not let a peer announce an unbounded frame and grow our buffer forever.
            if header + len > max_len {
                let _ = self.send_close(1009, "message too big");
                return Err(WsError::TooBig);
            }
            return Ok(FrameOutcome::NeedMore);
        }
        let mut payload = self.buf[header..header + len].to_vec();
        if let Some(m) = mask {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= m[i % 4];
            }
        }
        self.buf.drain(..header + len);

        if op as u8 >= 8 {
            if !fin || len > 125 {
                return Err(WsError::Protocol("invalid control frame".into()));
            }
            return Ok(FrameOutcome::Control(op, payload));
        }
        Ok(FrameOutcome::Data(op, payload, fin))
    }

    /// Forcibly drops the transport.
    pub fn shutdown(&mut self) {
        self.stream.shutdown();
    }
}

enum FrameOutcome {
    NeedMore,
    Control(Opcode, Vec<u8>),
    Data(Opcode, Vec<u8>, bool),
}

fn parse_close_payload(payload: &[u8]) -> (u16, String) {
    if payload.len() < 2 {
        return (1005, String::new());
    }
    let code = u16::from_be_bytes([payload[0], payload[1]]);
    let reason = String::from_utf8_lossy(&payload[2..]).into_owned();
    (if code == 1005 { 1006 } else { code }, reason)
}

/// DNS with a timeout (the system resolver can block far too long), then TCP.
pub(crate) fn dial(host: &str, port: u16, connect_timeout: Duration, deadline: Instant) -> Result<TcpStream, String> {
    // Through the network's proxy, as page loads go (`crate::proxy`).
    if let Some(proxy) = crate::proxy::proxy_for(host) {
        let by = (Instant::now() + connect_timeout).min(deadline);
        return crate::proxy::connect_tunnel(&proxy, host.trim_start_matches('[').trim_end_matches(']'), port, by);
    }
    let addrs: Vec<SocketAddr> = if let Ok(ip) = host.trim_start_matches('[').trim_end_matches(']').parse() {
        vec![SocketAddr::new(ip, port)]
    } else {
        let (tx, rx) = mpsc::channel();
        let name = format!("{host}:{port}");
        std::thread::Builder::new()
            .name("nirvana-ws-dns".into())
            .spawn(move || {
                let _ = tx.send(name.to_socket_addrs().map(|a| a.collect::<Vec<_>>()));
            })
            .map_err(|e| format!("dns thread: {e}"))?;
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(a)) if !a.is_empty() => a,
            Ok(_) => return Err(format!("dns: {host} not found")),
            Err(_) => return Err(format!("dns: {host} timed out")),
        }
    };
    let mut last = "no address".to_string();
    for addr in addrs.iter().take(4) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("connect timed out".to_string());
        }
        match TcpStream::connect_timeout(addr, connect_timeout.min(left)) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last = format!("{addr}: {e}"),
        }
    }
    Err(format!("connect failed: {last}"))
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ws_urls() {
        let u = parse_ws_url("ws://example.com/chat?room=5").unwrap();
        assert_eq!(u.host, "example.com");
        assert_eq!(u.port, 80);
        assert_eq!(u.path, "/chat?room=5");
        assert!(!u.secure);

        let u = parse_ws_url("wss://EXAMPLE.com:8443").unwrap();
        assert_eq!(u.host, "example.com");
        assert_eq!(u.port, 8443);
        assert_eq!(u.path, "/");
        assert!(u.secure);
        assert_eq!(u.host_with_port(), "example.com:8443");

        assert_eq!(parse_ws_url("ws://[::1]:9000/x").unwrap().host, "[::1]");
        assert!(parse_ws_url("http://example.com").is_err());
        assert!(parse_ws_url("ws://host:notaport/").is_err());
    }

    #[test]
    fn accept_key_matches_rfc_example() {
        // The worked example in RFC 6455 §1.3.
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn base64_roundtrip() {
        for len in 0..64usize {
            let data: Vec<u8> = (0..len as u8).map(|i| i.wrapping_mul(37).wrapping_add(len as u8)).collect();
            let enc = base64_encode(&data);
            assert_eq!(base64_decode(&enc).unwrap(), data, "len {len}");
        }
    }

    #[test]
    fn frame_encode_masks_and_lengths() {
        let mut rng = 0x1234_5678_9ABC_DEF0u64;
        // Small payload: 2-byte header + 4-byte mask + payload.
        let f = encode_client_frame(Opcode::Text, b"hi", &mut rng);
        assert_eq!(f.len(), 2 + 4 + 2);
        assert_eq!(f[0], 0x81);
        assert_eq!(f[1] & 0x80, 0x80);
        assert_eq!((f[1] & 0x7F) as usize, 2);

        // 16-bit length boundary.
        let big = vec![b'x'; 300];
        let f = encode_client_frame(Opcode::Binary, &big, &mut rng);
        assert_eq!(f.len(), 4 + 4 + 300);
        assert_eq!(f[1] & 0x7F, 126);
        assert_eq!(&(f[2..4]), &300u16.to_be_bytes());

        // 64-bit length boundary.
        let huge = vec![b'y'; 70_000];
        let f = encode_client_frame(Opcode::Binary, &huge, &mut rng);
        assert_eq!(f[1] & 0x7F, 127);
        assert_eq!(&f[2..10], &(70_000u64).to_be_bytes());
    }

    #[test]
    fn decode_roundtrips_masked_frames() {
        let mut rng = 42u64;
        for len in [0usize, 1, 5, 125, 126, 127, 65_535, 65_536] {
            let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let frame = encode_client_frame(Opcode::Binary, &payload, &mut rng);
            let (client, _server) = loopback_pair();
            let mut client = WsClient { stream: Stream::Plain(client), buf: frame, rng: 7 };
            let msg = client.read_message(MAX_WS_MESSAGE).unwrap();
            assert_eq!(msg, Incoming::Binary(payload), "len {len}");
        }
    }

    /// A client socket whose peer is accepted and held open, with a tiny read timeout
    /// so the decoder never blocks on an empty wire while it still has buffered frames.
    fn loopback_pair() -> (TcpStream, TcpStream) {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let server = listener.incoming().next().unwrap().unwrap();
        let _ = client.set_read_timeout(Some(Duration::from_millis(5)));
        (client, server)
    }

    #[test]
    fn fragmentation_and_ping_are_handled() {
        // Stream: first fragment (text, !fin), a ping, then the continuation (fin).
        let mut bytes = vec![0x01, 0x03, b'a', b'b', b'c'];
        bytes.extend_from_slice(&[0x89, 0x01, 0x07]); // unmasked ping payload 0x07
        bytes.extend_from_slice(&[0x80, 0x02, b'd', b'e']);
        let (client, _server) = loopback_pair();
        let mut client = WsClient { stream: Stream::Plain(client), buf: bytes, rng: 7 };
        let msg = client.read_message(MAX_WS_MESSAGE).unwrap();
        assert_eq!(msg, Incoming::Text("abcde".to_string()));
    }

    #[test]
    fn close_payload_parses() {
        assert_eq!(parse_close_payload(&[]), (1005, String::new()));
        assert_eq!(parse_close_payload(&[0x03, 0xE8]), (1000, String::new()));
        assert_eq!(
            parse_close_payload(&[0x03, 0xE9, b'b', b'y', b'e']),
            (1001, "bye".to_string())
        );
    }
}
