//! HTTP/1.1 message framing (RFC 9112): request serialisation, status line and header
//! parsing, and `Content-Length`, chunked and close-delimited bodies.

use crate::client::ClientError;
use crate::tls::{is_timeout, Stream};
use std::io::{Read, Write};
use std::time::Instant;

const MAX_HEAD_BYTES: usize = 256 * 1024;

/// A connection with a read buffer that persists across keep-alive requests.
#[derive(Debug)]
pub struct Conn {
    pub stream: Stream,
    buf: Vec<u8>,
    pos: usize,
    pub idle_since: Instant,
    /// Served at least one response before: a failure before any byte of the next
    /// response means the server closed it while idle.
    pub reused: bool,
}

/// Status and headers of a response.
#[derive(Debug, Clone)]
pub struct Head {
    pub status: u16,
    pub http11: bool,
    pub headers: Vec<(String, String)>,
}

impl Head {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

impl Conn {
    pub fn new(stream: Stream) -> Self {
        Self { stream, buf: Vec::with_capacity(16 * 1024), pos: 0, idle_since: Instant::now(), reused: false }
    }

    fn buffered(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    /// Reads more bytes into the buffer; returns 0 at end of stream.
    fn fill(&mut self, deadline: Instant) -> Result<usize, ClientError> {
        if self.pos > 0 && self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ClientError::Timeout);
        }
        self.stream.set_read_timeout(left).map_err(ClientError::io)?;
        let old = self.buf.len();
        self.buf.resize(old + 64 * 1024, 0);
        let r = self.stream.read(&mut self.buf[old..]);
        let n = match r {
            Ok(n) => n,
            Err(e) => {
                self.buf.truncate(old);
                return Err(if is_timeout(&e) { ClientError::Timeout } else { ClientError::io(e) });
            }
        };
        self.buf.truncate(old + n);
        Ok(n)
    }

    fn take(&mut self, n: usize) -> &[u8] {
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        s
    }

    /// One CRLF-terminated line (without the line ending).
    fn line(&mut self, deadline: Instant) -> Result<String, ClientError> {
        loop {
            if let Some(i) = self.buffered().iter().position(|&b| b == b'\n') {
                let raw = self.take(i + 1);
                let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
                let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
                return Ok(latin1(raw));
            }
            if self.buffered().len() > MAX_HEAD_BYTES {
                return Err(ClientError::Protocol("header line too long".into()));
            }
            if self.fill(deadline)? == 0 {
                return Err(ClientError::Truncated);
            }
        }
    }
}

fn latin1(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => b.iter().map(|&c| char::from(c)).collect(),
    }
}

/// Writes a request. `headers` must not contain `Host` or `Content-Length`.
pub fn send_request(
    conn: &mut Conn,
    method: &str,
    target: &str,
    authority: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    deadline: Instant,
) -> Result<(), ClientError> {
    let mut out = Vec::with_capacity(512 + body.map_or(0, <[u8]>::len));
    out.extend_from_slice(format!("{method} {target} HTTP/1.1\r\nHost: {authority}\r\n").as_bytes());
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("content-length") {
            continue;
        }
        // Header injection guard: values never contain line breaks on the wire.
        if k.bytes().chain(v.bytes()).any(|b| b == b'\r' || b == b'\n') {
            continue;
        }
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(v.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    let needs_length = body.is_some() || matches!(method, "POST" | "PUT" | "PATCH");
    if needs_length {
        out.extend_from_slice(format!("Content-Length: {}\r\n", body.map_or(0, <[u8]>::len)).as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    if let Some(b) = body {
        out.extend_from_slice(b);
    }
    let left = deadline.saturating_duration_since(Instant::now());
    conn.stream.set_write_timeout(left).map_err(ClientError::io)?;
    let r = conn.stream.write_all(&out).and_then(|_| conn.stream.flush());
    r.map_err(|e| if conn.reused { ClientError::Stale } else if is_timeout(&e) { ClientError::Timeout } else { ClientError::io(e) })
}

fn head_closed(e: ClientError) -> ClientError {
    match e {
        ClientError::Truncated => ClientError::Protocol("connection closed inside the response head".into()),
        e => e,
    }
}

fn read_head(conn: &mut Conn, deadline: Instant) -> Result<Head, ClientError> {
    let status_line = loop {
        // A reused connection that is closed before the first byte was closed while idle.
        if conn.buffered().is_empty() {
            match conn.fill(deadline) {
                Ok(0) | Err(ClientError::Io(_)) if conn.reused => return Err(ClientError::Stale),
                Ok(0) => return Err(ClientError::Protocol("connection closed before response".into())),
                Ok(_) => {}
                Err(e) => return Err(e),
            }
        }
        let l = conn.line(deadline).map_err(head_closed)?;
        if !l.is_empty() {
            break l; // tolerate stray blank lines before the status line
        }
    };
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err(ClientError::Protocol(format!("bad status line: {status_line:.60}")));
    }
    let status = parts
        .next()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|s| (100..1000).contains(s))
        .ok_or_else(|| ClientError::Protocol(format!("bad status line: {status_line:.60}")))?;
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut total = 0;
    loop {
        let l = conn.line(deadline).map_err(head_closed)?;
        if l.is_empty() {
            break;
        }
        total += l.len();
        if total > MAX_HEAD_BYTES {
            return Err(ClientError::Protocol("response headers too large".into()));
        }
        // Obsolete line folding continues the previous value.
        if l.starts_with([' ', '\t']) {
            if let Some(last) = headers.last_mut() {
                last.1.push(' ');
                last.1.push_str(l.trim());
            }
            continue;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    Ok(Head { status, http11: version != "HTTP/1.0", headers })
}

/// Appends `n` body bytes; `Err(Truncated)` if the server closed early.
fn read_exact_into(conn: &mut Conn, mut n: usize, out: &mut Vec<u8>, limit: usize, deadline: Instant) -> Result<(), ClientError> {
    if out.len().saturating_add(n) > limit {
        return Err(ClientError::BodyTooLarge);
    }
    while n > 0 {
        if conn.buffered().is_empty() && conn.fill(deadline)? == 0 {
            return Err(ClientError::Truncated);
        }
        let k = n.min(conn.buffered().len());
        out.extend_from_slice(conn.take(k));
        n -= k;
    }
    Ok(())
}

/// Reads a whole response: the head by `head_deadline`, the body by `deadline`. Returns
/// the head, the (still content-encoded) body and whether the connection can carry another
/// request. A body cut short by the server is returned as far as it arrived, as browsers
/// render partial downloads.
pub fn read_response(conn: &mut Conn, method: &str, head_deadline: Instant, limit: usize, deadline: Instant) -> Result<(Head, Vec<u8>, bool), ClientError> {
    let mut head = read_head(conn, head_deadline)?;
    // Interim responses (100 Continue, 103 Early Hints) precede the final one.
    while (100..200).contains(&head.status) && head.status != 101 {
        conn.reused = false;
        head = read_head(conn, head_deadline)?;
    }
    let mut body = Vec::new();
    match read_body(conn, method, &head, &mut body, limit, deadline) {
        Ok(keep) => Ok((head, body, keep)),
        Err(ClientError::Truncated) => Ok((head, body, false)),
        Err(e) => Err(e),
    }
}

fn read_body(conn: &mut Conn, method: &str, head: &Head, body: &mut Vec<u8>, limit: usize, deadline: Instant) -> Result<bool, ClientError> {
    let close = head.header("connection").is_some_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case("close")));
    let mut keep_alive = head.http11 && !close;
    let no_body = method == "HEAD" || head.status == 204 || head.status == 304 || (100..200).contains(&head.status);
    if no_body {
        // nothing
    } else if head.header("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        loop {
            let line = conn.line(deadline)?;
            let size_hex = line.split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(size_hex, 16)
                .map_err(|_| ClientError::Protocol(format!("bad chunk size {size_hex:.20}")))?;
            if size == 0 {
                // Trailers, then the blank line.
                while !conn.line(deadline)?.is_empty() {}
                break;
            }
            read_exact_into(conn, size, body, limit, deadline)?;
            if !conn.line(deadline)?.is_empty() {
                return Err(ClientError::Protocol("missing CRLF after chunk".into()));
            }
        }
    } else if let Some(len) = head.header("content-length") {
        let n: usize = len
            .split(',')
            .next()
            .and_then(|v| v.trim().parse().ok())
            .ok_or_else(|| ClientError::Protocol("bad content-length".into()))?;
        body.reserve(n.min(limit));
        read_exact_into(conn, n, body, limit, deadline)?;
    } else {
        // Delimited by the server closing the connection.
        keep_alive = false;
        loop {
            if !conn.buffered().is_empty() {
                let k = conn.buffered().len();
                if body.len() + k > limit {
                    return Err(ClientError::BodyTooLarge);
                }
                body.extend_from_slice(conn.take(k));
            }
            if conn.fill(deadline)? == 0 {
                break;
            }
        }
    }
    // Leftover bytes mean the server sent something we did not ask for: do not reuse.
    if !conn.buffered().is_empty() {
        keep_alive = false;
    }
    Ok(keep_alive)
}
