//! The network half of `EventSource` (HTML §9.2): one long-lived HTTP/1.1 GET whose
//! `text/event-stream` body is read as it arrives and parsed into events.
//!
//! The ordinary client (`client.rs`) reads a whole body before it returns, which never
//! happens for an event stream, so this opens its own connection: plain TCP or TLS
//! (`tls::connect`, HTTP/1.1 only), follows up to five redirects, and decodes
//! `Transfer-Encoding: chunked` incrementally. Bodies are asked for uncompressed.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use nirvana_url::Url;

use crate::tls::{self, Stream};
use crate::web_security::{SseEvent, SseParser};
use crate::ws::dial;

const MAX_HEAD: usize = 64 * 1024;
const MAX_REDIRECTS: usize = 5;

/// Why a stream could not be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseOpenError {
    /// The server answered, but not with a `200` `text/event-stream`: the page's
    /// `EventSource` fails for good (no reconnect).
    Fatal(String),
    /// A network failure: the page's `EventSource` reconnects later.
    Network(String),
}

/// What reading the stream produced.
#[derive(Debug)]
pub enum SseRead {
    /// Zero or more events (none when the wait ran out with nothing new).
    Events(Vec<SseEvent>),
    /// The server ended the body or the connection broke: reconnect.
    Ended(String),
}

/// An open event stream.
pub struct SseStream {
    stream: Stream,
    /// Body bytes read past the response head, not yet decoded.
    pending: Vec<u8>,
    chunked: Option<ChunkedDecoder>,
    /// Body bytes left for a `Content-Length` body.
    remaining: Option<u64>,
    /// The body ended while events were still to be handed out.
    ended: Option<String>,
    /// The URL the stream finally came from, after redirects.
    pub final_url: Url,
    /// The response headers (names as sent).
    pub headers: Vec<(String, String)>,
}

impl std::fmt::Debug for SseStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SseStream").field("final_url", &self.final_url.as_str()).finish()
    }
}

fn default_port(url: &Url) -> u16 {
    match url.port() {
        0 => {
            if url.scheme() == "https" {
                443
            } else {
                80
            }
        }
        p => p,
    }
}

fn header<'a>(head: &'a [(String, String)], name: &str) -> Option<&'a str> {
    head.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// Opens `url` as an event stream. `headers` are sent as given (cookies, Origin,
/// Last-Event-ID); `Accept`, `Cache-Control` and `Accept-Encoding` are added.
pub fn open(url: &Url, headers: &[(String, String)], timeout: Duration) -> Result<SseStream, SseOpenError> {
    let deadline = Instant::now() + timeout;
    let mut url = url.clone();
    for _ in 0..=MAX_REDIRECTS {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(SseOpenError::Fatal(format!("unsupported scheme {}", url.scheme())));
        }
        let host = url.host().unwrap_or("").to_string();
        if host.is_empty() {
            return Err(SseOpenError::Fatal("no host".into()));
        }
        let port = default_port(&url);
        let tcp = dial(&host, port, timeout, deadline).map_err(SseOpenError::Network)?;
        let mut stream = if url.scheme() == "https" {
            tls::connect(&host, tcp, false).map_err(SseOpenError::Network)?.0
        } else {
            Stream::Plain(tcp)
        };
        let mut target = url.path().to_string();
        if target.is_empty() {
            target.push('/');
        }
        if let Some(q) = url.query() {
            target.push('?');
            target.push_str(q);
        }
        let host_header = if port == default_port_for(url.scheme()) { host.clone() } else { format!("{host}:{port}") };
        let mut req = format!(
            "GET {target} HTTP/1.1\r\nHost: {host_header}\r\nAccept: text/event-stream\r\n\
             Cache-Control: no-cache\r\nAccept-Encoding: identity\r\nConnection: keep-alive\r\n"
        );
        for (k, v) in headers {
            let clean = !k.is_empty() && k.chars().all(|c| c.is_ascii_graphic() && c != ':') && !v.contains(['\r', '\n']);
            if clean {
                req.push_str(&format!("{k}: {v}\r\n"));
            }
        }
        req.push_str("\r\n");
        stream
            .write_all(req.as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|e| SseOpenError::Network(format!("write: {e}")))?;

        let (status, head, rest) = read_head(&mut stream, deadline)?;
        if matches!(status, 301 | 302 | 303 | 307 | 308)
            && let Some(loc) = header(&head, "location")
        {
            url = url.join(loc).map_err(|e| SseOpenError::Fatal(format!("bad redirect: {e:?}")))?;
            continue;
        }
        if status != 200 {
            return Err(SseOpenError::Fatal(format!("HTTP {status}")));
        }
        let ctype = header(&head, "content-type").unwrap_or("");
        let mime = ctype.split(';').next().unwrap_or("").trim();
        if !mime.eq_ignore_ascii_case("text/event-stream") {
            return Err(SseOpenError::Fatal(format!("content type {mime:?} is not text/event-stream")));
        }
        let chunked = header(&head, "transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked"));
        let remaining = if chunked { None } else { header(&head, "content-length").and_then(|v| v.trim().parse().ok()) };
        return Ok(SseStream {
            stream,
            pending: rest,
            chunked: chunked.then(ChunkedDecoder::default),
            remaining,
            ended: None,
            final_url: url,
            headers: head,
        });
    }
    Err(SseOpenError::Fatal("too many redirects".into()))
}

fn default_port_for(scheme: &str) -> u16 {
    if scheme == "https" { 443 } else { 80 }
}

type Head = (u16, Vec<(String, String)>, Vec<u8>);

fn read_head(stream: &mut Stream, deadline: Instant) -> Result<Head, SseOpenError> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > MAX_HEAD {
            return Err(SseOpenError::Fatal("response head too large".into()));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(SseOpenError::Network("timed out waiting for the response".into()));
        }
        let _ = stream.set_read_timeout(left.min(Duration::from_millis(500)));
        match stream.read(&mut tmp) {
            Ok(0) => return Err(SseOpenError::Network("connection closed before a response".into())),
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(SseOpenError::Network(format!("read: {e}"))),
        }
    };
    let text = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let head = lines
        .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
        .collect();
    Ok((status, head, buf[end..].to_vec()))
}

impl SseStream {
    /// Waits up to `wait` for more of the body and returns the events it completed.
    pub fn read(&mut self, parser: &mut SseParser, wait: Duration) -> SseRead {
        if let Some(reason) = self.ended.take() {
            return SseRead::Ended(reason);
        }
        let mut events = Vec::new();
        if !self.pending.is_empty() {
            let raw = std::mem::take(&mut self.pending);
            if let Some(end) = self.feed(parser, &raw, &mut events) {
                return self.end_with(events, end);
            }
        }
        if !events.is_empty() {
            return SseRead::Events(events);
        }
        let _ = self.stream.set_read_timeout(wait.max(Duration::from_millis(1)));
        let mut tmp = [0u8; 8192];
        match self.stream.read(&mut tmp) {
            Ok(0) => self.end_with(events, "the server closed the stream".into()),
            Ok(n) => match self.feed(parser, &tmp[..n], &mut events) {
                Some(end) => self.end_with(events, end),
                None => SseRead::Events(events),
            },
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                SseRead::Events(events)
            }
            Err(e) => self.end_with(events, format!("read: {e}")),
        }
    }

    /// Events that arrived together with the end of the body go out first; the end
    /// follows on the next read.
    fn end_with(&mut self, events: Vec<SseEvent>, reason: String) -> SseRead {
        if events.is_empty() {
            SseRead::Ended(reason)
        } else {
            self.ended = Some(reason);
            SseRead::Events(events)
        }
    }

    /// Decodes `raw` body bytes into `events`; `Some(reason)` once the body is over.
    fn feed(&mut self, parser: &mut SseParser, raw: &[u8], events: &mut Vec<SseEvent>) -> Option<String> {
        let (body, done) = match self.chunked.as_mut() {
            Some(dec) => dec.feed(raw),
            None => {
                let take = match self.remaining {
                    Some(left) => (left.min(raw.len() as u64)) as usize,
                    None => raw.len(),
                };
                if let Some(left) = self.remaining.as_mut() {
                    *left -= take as u64;
                }
                (raw[..take].to_vec(), self.remaining == Some(0))
            }
        };
        events.extend(parser.feed(&body));
        done.then(|| "the server ended the stream".to_string())
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ChunkState {
    #[default]
    Size,
    SizeExt,
    SizeLf,
    Data,
    DataCr,
    DataLf,
    Done,
}

/// Incremental `Transfer-Encoding: chunked` decoder.
#[derive(Debug, Default)]
pub struct ChunkedDecoder {
    state: ChunkState,
    size: u64,
    left: u64,
}

impl ChunkedDecoder {
    /// Returns the payload bytes in `input` and whether the last chunk has been seen.
    pub fn feed(&mut self, input: &[u8]) -> (Vec<u8>, bool) {
        let mut out = Vec::with_capacity(input.len());
        let mut i = 0;
        while i < input.len() {
            let b = input[i];
            match self.state {
                ChunkState::Size => match b {
                    b'0'..=b'9' | b'a'..=b'f' | b'A'..=b'F' => {
                        let d = (b as char).to_digit(16).unwrap_or(0) as u64;
                        self.size = self.size.saturating_mul(16).saturating_add(d);
                    }
                    b';' | b' ' | b'\t' => self.state = ChunkState::SizeExt,
                    b'\r' => self.state = ChunkState::SizeLf,
                    b'\n' => self.start_data(),
                    _ => self.state = ChunkState::SizeExt,
                },
                ChunkState::SizeExt => match b {
                    b'\r' => self.state = ChunkState::SizeLf,
                    b'\n' => self.start_data(),
                    _ => {}
                },
                ChunkState::SizeLf => {
                    if b == b'\n' {
                        self.start_data();
                    }
                }
                ChunkState::Data => {
                    let n = (self.left.min((input.len() - i) as u64)) as usize;
                    out.extend_from_slice(&input[i..i + n]);
                    self.left -= n as u64;
                    i += n;
                    if self.left == 0 {
                        self.state = ChunkState::DataCr;
                    }
                    continue;
                }
                ChunkState::DataCr => self.state = if b == b'\r' { ChunkState::DataLf } else { self.next_size() },
                ChunkState::DataLf => self.state = self.next_size(),
                ChunkState::Done => return (out, true),
            }
            i += 1;
        }
        (out, self.state == ChunkState::Done)
    }

    fn start_data(&mut self) {
        if self.size == 0 {
            self.state = ChunkState::Done;
        } else {
            self.left = self.size;
            self.state = ChunkState::Data;
        }
        self.size = 0;
    }

    fn next_size(&mut self) -> ChunkState {
        self.size = 0;
        ChunkState::Size
    }
}

#[cfg(test)]
mod tests {
    use super::ChunkedDecoder;

    #[test]
    fn chunked_bodies_decode_across_any_split() {
        let raw = b"5\r\nhello\r\n7;ext=1\r\n world!\r\n0\r\n\r\n";
        for split in 0..raw.len() {
            let mut d = ChunkedDecoder::default();
            let (mut a, done_a) = d.feed(&raw[..split]);
            let (b, done_b) = d.feed(&raw[split..]);
            a.extend(b);
            assert_eq!(a, b"hello world!", "split at {split}");
            assert!(done_b || done_a);
        }
    }
}
