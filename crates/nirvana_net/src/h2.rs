//! HTTP/2 client connections (RFC 9113) over TLS with ALPN `h2`.
//!
//! One connection carries many concurrent requests. There is no background thread: the
//! threads waiting for responses take turns driving the socket, while starting a request
//! only queues frames, so nobody waits behind a read.

use crate::client::ClientError;
use crate::hpack;
use crate::tls::{is_timeout, Stream};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const POLL: Duration = Duration::from_millis(2);

const DATA: u8 = 0x0;
const HEADERS: u8 = 0x1;
const RST_STREAM: u8 = 0x3;
const SETTINGS: u8 = 0x4;
const PUSH_PROMISE: u8 = 0x5;
const PING: u8 = 0x6;
const GOAWAY: u8 = 0x7;
const WINDOW_UPDATE: u8 = 0x8;
const CONTINUATION: u8 = 0x9;

const END_STREAM: u8 = 0x1;
const ACK: u8 = 0x1;
const END_HEADERS: u8 = 0x4;
const PADDED: u8 = 0x8;
const PRIORITY_FLAG: u8 = 0x20;

const REFUSED_STREAM: u32 = 0x7;
const CANCEL: u32 = 0x8;

/// Our receive windows: large, so a fast server is never stalled waiting for updates.
const STREAM_WINDOW: u32 = 4 * 1024 * 1024;
const CONN_WINDOW: u32 = 16 * 1024 * 1024;
const MAX_FRAME: usize = 16_384; // we never raise SETTINGS_MAX_FRAME_SIZE

/// A response received over HTTP/2.
pub struct H2Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Default)]
struct StreamState {
    status: Option<u16>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    done: bool,
    /// Error code from RST_STREAM / GOAWAY; `Some(REFUSED_STREAM)` is safe to retry.
    reset: Option<u32>,
    too_large: bool,
    limit: usize,
    send_window: i64,
    recv_unacked: u32,
    /// Request body still to send, and how much of it has gone out.
    to_send: Vec<u8>,
    sent: usize,
    body_pending: bool,
}

struct PendingBlock {
    stream: u32,
    block: Vec<u8>,
    end_stream: bool,
    /// A PUSH_PROMISE block: decoded only to keep HPACK state in sync.
    push: bool,
}

/// Protocol state shared by every request on the connection.
struct Inner {
    /// Frames waiting to be written by whichever thread drives the socket next.
    wbuf: Vec<u8>,
    decoder: hpack::Decoder,
    encoder: hpack::Encoder,
    next_id: u32,
    streams: HashMap<u32, StreamState>,
    conn_send_window: i64,
    peer_initial_window: i64,
    peer_max_frame: usize,
    max_concurrent: usize,
    conn_recv_unacked: u32,
    goaway_last: Option<u32>,
    pending: Option<PendingBlock>,
}

/// The socket and its unparsed input. Only one thread at a time drives it.
struct Io {
    stream: Stream,
    rbuf: Vec<u8>,
}

/// A multiplexed HTTP/2 connection shared by every request to one origin.
///
/// Requests never wait for the socket: they queue frames under the state lock. One
/// waiting thread at a time takes the socket lock (`try_lock`), writes everyone's queued
/// frames, reads for at most `POLL`, dispatches the frames and wakes the others.
pub struct H2Conn {
    state: Mutex<Inner>,
    io: Mutex<Io>,
    wake: Condvar,
    dead: AtomicBool,
    pub last_used: Mutex<Instant>,
}

fn frame(out: &mut Vec<u8>, ty: u8, flags: u8, stream: u32, payload: &[u8]) {
    let len = payload.len() as u32;
    out.extend_from_slice(&[(len >> 16) as u8, (len >> 8) as u8, len as u8, ty, flags]);
    out.extend_from_slice(&(stream & 0x7FFF_FFFF).to_be_bytes());
    out.extend_from_slice(payload);
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn write_all(stream: &mut Stream, data: &[u8]) -> Result<(), ClientError> {
    if data.is_empty() {
        return Ok(());
    }
    stream.write_all(data).and_then(|_| stream.flush()).map_err(|e| if is_timeout(&e) { ClientError::Timeout } else { ClientError::io(e) })
}

impl H2Conn {
    /// Sends the connection preface and our settings on a TLS stream that negotiated `h2`.
    pub fn handshake(mut stream: Stream) -> Result<Self, ClientError> {
        let mut out = Vec::with_capacity(128);
        out.extend_from_slice(PREFACE);
        let mut settings = Vec::new();
        for (id, v) in [(0x2u16, 0u32), (0x4, STREAM_WINDOW), (0x6, 256 * 1024)] {
            settings.extend_from_slice(&id.to_be_bytes());
            settings.extend_from_slice(&v.to_be_bytes());
        }
        frame(&mut out, SETTINGS, 0, 0, &settings);
        frame(&mut out, WINDOW_UPDATE, 0, 0, &(CONN_WINDOW - 65_535).to_be_bytes());
        stream.set_write_timeout(Duration::from_secs(10)).map_err(ClientError::io)?;
        write_all(&mut stream, &out)?;
        stream.set_read_timeout(POLL).map_err(ClientError::io)?;
        let state = Inner {
            wbuf: Vec::new(),
            decoder: hpack::Decoder::new(4096),
            encoder: hpack::Encoder,
            next_id: 1,
            streams: HashMap::new(),
            conn_send_window: 65_535,
            peer_initial_window: 65_535,
            peer_max_frame: MAX_FRAME,
            max_concurrent: 100,
            conn_recv_unacked: 0,
            goaway_last: None,
            pending: None,
        };
        Ok(Self {
            state: Mutex::new(state),
            io: Mutex::new(Io { stream, rbuf: Vec::with_capacity(64 * 1024) }),
            wake: Condvar::new(),
            dead: AtomicBool::new(false),
            last_used: Mutex::new(Instant::now()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether a new request may be started on this connection.
    pub fn usable(&self) -> bool {
        if self.is_dead() {
            return false;
        }
        let g = self.lock();
        g.goaway_last.is_none() && g.streams.len() < g.max_concurrent && g.next_id < 0x7FFF_0000
    }

    pub fn is_dead(&self) -> bool {
        self.dead.load(Ordering::Relaxed)
    }

    fn fail(&self) {
        self.dead.store(true, Ordering::Relaxed);
        for s in self.lock().streams.values_mut() {
            s.done = true;
        }
        self.wake.notify_all();
    }

    /// One turn at the socket: write queued frames, read for up to `POLL`, dispatch.
    fn drive(&self, io: &mut Io) -> Result<(), ClientError> {
        let out = std::mem::take(&mut self.lock().wbuf);
        write_all(&mut io.stream, &out)?;
        let mut tmp = [0u8; 32 * 1024];
        match io.stream.read(&mut tmp) {
            Ok(0) => return Err(ClientError::Io("connection closed by server".into())),
            Ok(n) => io.rbuf.extend_from_slice(&tmp[..n]),
            Err(e) if is_timeout(&e) => return Ok(()),
            Err(e) => return Err(ClientError::io(e)),
        }
        let out = {
            let mut g = self.lock();
            let mut off = 0;
            while io.rbuf.len() - off >= 9 {
                let h = &io.rbuf[off..off + 9];
                let len = (usize::from(h[0]) << 16) | (usize::from(h[1]) << 8) | usize::from(h[2]);
                if len > MAX_FRAME {
                    return Err(ClientError::Protocol("frame larger than SETTINGS_MAX_FRAME_SIZE".into()));
                }
                if io.rbuf.len() - off < 9 + len {
                    break;
                }
                let (ty, flags, sid) = (h[3], h[4], be32(&h[5..9]) & 0x7FFF_FFFF);
                let payload = io.rbuf[off + 9..off + 9 + len].to_vec();
                off += 9 + len;
                g.on_frame(ty, flags, sid, &payload)?;
            }
            io.rbuf.drain(..off);
            // Window updates may have unblocked request bodies.
            let pending: Vec<u32> = g.streams.iter().filter(|(_, s)| s.body_pending).map(|(&id, _)| id).collect();
            for id in pending {
                g.pump_body(id);
            }
            std::mem::take(&mut g.wbuf)
        };
        self.wake.notify_all();
        write_all(&mut io.stream, &out)
    }

    /// Sends one request and waits for its complete response. `headers` are regular
    /// (non-pseudo) headers; connection-specific ones are dropped as HTTP/2 requires.
    /// `ClientError::Stale` means the request was never processed and may be retried.
    #[allow(clippy::too_many_arguments)]
    pub fn request(
        &self,
        method: &str,
        scheme: &str,
        authority: &str,
        path: &str,
        headers: &[(String, String)],
        body: Option<&[u8]>,
        deadline: Instant,
        limit: usize,
    ) -> Result<H2Response, ClientError> {
        let id = {
            let mut g = self.lock();
            if self.is_dead() || g.goaway_last.is_some() || g.streams.len() >= g.max_concurrent {
                return Err(ClientError::Stale);
            }
            let id = g.next_id;
            g.next_id += 2;
            let lower: Vec<(String, String)> = headers
                .iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
                .filter(|(k, v)| {
                    !matches!(
                        k.as_str(),
                        "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade" | "host" | "content-length"
                    ) && !(k == "te" && !v.eq_ignore_ascii_case("trailers"))
                })
                .collect();
            let body = body.filter(|b| !b.is_empty());
            let length = body.map(|b| b.len().to_string());
            let mut list: Vec<(&str, &str)> =
                vec![(":method", method), (":scheme", scheme), (":authority", authority), (":path", path)];
            list.extend(lower.iter().map(|(k, v)| (k.as_str(), v.as_str())));
            if let Some(l) = &length {
                list.push(("content-length", l));
            }
            let block = g.encoder.encode(list);
            // HEADERS, then CONTINUATION frames if the block exceeds the peer's frame size.
            let max = g.peer_max_frame;
            let chunks: Vec<&[u8]> = if block.is_empty() { vec![&[][..]] } else { block.chunks(max).collect() };
            for (i, chunk) in chunks.iter().enumerate() {
                let last = i + 1 == chunks.len();
                let mut flags = if last { END_HEADERS } else { 0 };
                let ty = if i == 0 { HEADERS } else { CONTINUATION };
                if i == 0 && body.is_none() {
                    flags |= END_STREAM;
                }
                frame(&mut g.wbuf, ty, flags, id, chunk);
            }
            let window = g.peer_initial_window;
            g.streams.insert(
                id,
                StreamState {
                    limit,
                    send_window: window,
                    to_send: body.map(<[u8]>::to_vec).unwrap_or_default(),
                    body_pending: body.is_some(),
                    ..Default::default()
                },
            );
            g.pump_body(id);
            id
        };
        *self.last_used.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
        loop {
            {
                let mut g = self.lock();
                if let Some(s) = g.streams.get(&id)
                    && s.done
                {
                    let s = g.streams.remove(&id).unwrap_or_default();
                    drop(g);
                    return self.finish(s);
                }
                if !g.streams.contains_key(&id) {
                    return Err(ClientError::Stale);
                }
                if Instant::now() >= deadline {
                    frame(&mut g.wbuf, RST_STREAM, 0, id, &CANCEL.to_be_bytes());
                    g.streams.remove(&id);
                    return Err(ClientError::Timeout);
                }
            }
            match self.io.try_lock() {
                Ok(mut io) => {
                    if let Err(e) = self.drive(&mut io) {
                        drop(io);
                        self.fail();
                        let started = self.lock().streams.remove(&id).is_some_and(|s| s.status.is_some());
                        return Err(if started { e } else { ClientError::Stale });
                    }
                }
                Err(_) => {
                    // Another thread is at the socket; it wakes us after each dispatch.
                    let g = self.lock();
                    if !g.streams.get(&id).is_some_and(|s| s.done) {
                        let _ = self.wake.wait_timeout(g, POLL * 2);
                    }
                }
            }
        }
    }

    fn finish(&self, s: StreamState) -> Result<H2Response, ClientError> {
        if s.too_large {
            return Err(ClientError::BodyTooLarge);
        }
        if let Some(code) = s.reset {
            // Refused, or cut by GOAWAY before the server processed it: retryable.
            return Err(if code == REFUSED_STREAM && s.status.is_none() {
                ClientError::Stale
            } else {
                ClientError::Protocol(format!("stream reset (code {code})"))
            });
        }
        let Some(status) = s.status else {
            return Err(if self.is_dead() { ClientError::Stale } else { ClientError::Protocol("stream ended without headers".into()) });
        };
        Ok(H2Response { status, headers: s.headers, body: s.body })
    }
}

impl Inner {
    /// Sends as much of a stream's request body as the flow-control windows allow.
    fn pump_body(&mut self, id: u32) {
        let max = self.peer_max_frame;
        let mut conn_window = self.conn_send_window;
        let Some(s) = self.streams.get_mut(&id) else { return };
        if !s.body_pending {
            return;
        }
        let mut out = Vec::new();
        while s.sent < s.to_send.len() {
            let room = s.send_window.min(conn_window).max(0) as usize;
            let n = room.min(max).min(s.to_send.len() - s.sent);
            if n == 0 {
                break;
            }
            let last = s.sent + n == s.to_send.len();
            frame(&mut out, DATA, if last { END_STREAM } else { 0 }, id, &s.to_send[s.sent..s.sent + n]);
            s.sent += n;
            s.send_window -= n as i64;
            conn_window -= n as i64;
        }
        if s.sent == s.to_send.len() {
            s.body_pending = false;
            s.to_send = Vec::new();
        }
        self.conn_send_window = conn_window;
        self.wbuf.extend_from_slice(&out);
    }

    fn strip_padding(flags: u8, p: &[u8]) -> Result<&[u8], ClientError> {
        if flags & PADDED == 0 {
            return Ok(p);
        }
        let pad = usize::from(*p.first().ok_or_else(|| ClientError::Protocol("empty padded frame".into()))?);
        p.get(1..p.len().saturating_sub(pad)).filter(|_| pad < p.len()).ok_or_else(|| ClientError::Protocol("bad padding".into()))
    }

    fn on_frame(&mut self, ty: u8, flags: u8, sid: u32, p: &[u8]) -> Result<(), ClientError> {
        if self.pending.is_some() && ty != CONTINUATION {
            return Err(ClientError::Protocol("expected CONTINUATION".into()));
        }
        match ty {
            DATA => {
                let total = p.len() as u32;
                let data = Self::strip_padding(flags, p)?;
                // Flow control counts the whole frame, padding included.
                self.conn_recv_unacked += total;
                if self.conn_recv_unacked >= CONN_WINDOW / 4 {
                    frame(&mut self.wbuf, WINDOW_UPDATE, 0, 0, &self.conn_recv_unacked.to_be_bytes());
                    self.conn_recv_unacked = 0;
                }
                if let Some(s) = self.streams.get_mut(&sid) {
                    if s.body.len() + data.len() > s.limit {
                        s.too_large = true;
                        s.done = true;
                        frame(&mut self.wbuf, RST_STREAM, 0, sid, &CANCEL.to_be_bytes());
                        return Ok(());
                    }
                    s.body.extend_from_slice(data);
                    s.recv_unacked += total;
                    if flags & END_STREAM != 0 {
                        s.done = true;
                    } else if s.recv_unacked >= STREAM_WINDOW / 2 {
                        frame(&mut self.wbuf, WINDOW_UPDATE, 0, sid, &s.recv_unacked.to_be_bytes());
                        s.recv_unacked = 0;
                    }
                }
            }
            HEADERS => {
                let mut b = Self::strip_padding(flags, p)?;
                if flags & PRIORITY_FLAG != 0 {
                    b = b.get(5..).ok_or_else(|| ClientError::Protocol("short HEADERS".into()))?;
                }
                self.pending = Some(PendingBlock { stream: sid, block: b.to_vec(), end_stream: flags & END_STREAM != 0, push: false });
                if flags & END_HEADERS != 0 {
                    self.finish_block()?;
                }
            }
            CONTINUATION => {
                let Some(pb) = self.pending.as_mut().filter(|pb| pb.stream == sid) else {
                    return Err(ClientError::Protocol("unexpected CONTINUATION".into()));
                };
                pb.block.extend_from_slice(p);
                if pb.block.len() > 1024 * 1024 {
                    return Err(ClientError::Protocol("header block too large".into()));
                }
                if flags & END_HEADERS != 0 {
                    self.finish_block()?;
                }
            }
            RST_STREAM => {
                if let Some(s) = self.streams.get_mut(&sid) {
                    s.reset = Some(p.get(..4).map_or(0, be32));
                    s.done = true;
                }
            }
            SETTINGS => {
                if flags & ACK == 0 {
                    for kv in p.as_chunks::<6>().0 {
                        let (id, v) = (u16::from_be_bytes([kv[0], kv[1]]), be32(&kv[2..]));
                        match id {
                            0x3 => self.max_concurrent = (v as usize).max(1),
                            0x4 => {
                                if v > 0x7FFF_FFFF {
                                    return Err(ClientError::Protocol("bad initial window".into()));
                                }
                                let delta = i64::from(v) - self.peer_initial_window;
                                self.peer_initial_window = i64::from(v);
                                for s in self.streams.values_mut() {
                                    s.send_window += delta;
                                }
                            }
                            0x5 => self.peer_max_frame = (v as usize).clamp(MAX_FRAME, 16_777_215),
                            _ => {}
                        }
                    }
                    frame(&mut self.wbuf, SETTINGS, ACK, 0, &[]);
                }
            }
            PUSH_PROMISE => {
                // Push is disabled in our SETTINGS; refuse the promised stream but keep
                // HPACK in sync by decoding its header block.
                let b = Self::strip_padding(flags, p)?;
                let promised = b.get(..4).map_or(0, be32) & 0x7FFF_FFFF;
                frame(&mut self.wbuf, RST_STREAM, 0, promised, &REFUSED_STREAM.to_be_bytes());
                self.pending = Some(PendingBlock { stream: sid, block: b.get(4..).unwrap_or(&[]).to_vec(), end_stream: false, push: true });
                if flags & END_HEADERS != 0 {
                    self.finish_block()?;
                }
            }
            PING => {
                if flags & ACK == 0 && p.len() == 8 {
                    frame(&mut self.wbuf, PING, ACK, 0, p);
                }
            }
            GOAWAY => {
                let last = p.get(..4).map_or(0, be32) & 0x7FFF_FFFF;
                self.goaway_last = Some(last);
                for (&id, s) in self.streams.iter_mut() {
                    if id > last {
                        s.reset = Some(REFUSED_STREAM); // never processed: safe to retry
                        s.done = true;
                    }
                }
            }
            WINDOW_UPDATE => {
                let inc = i64::from(p.get(..4).map_or(0, be32) & 0x7FFF_FFFF);
                if sid == 0 {
                    self.conn_send_window += inc;
                } else if let Some(s) = self.streams.get_mut(&sid) {
                    s.send_window += inc;
                }
            }
            _ => {} // PRIORITY and unknown frame types are ignored
        }
        Ok(())
    }

    fn finish_block(&mut self) -> Result<(), ClientError> {
        let Some(pb) = self.pending.take() else { return Ok(()) };
        // Always decode, even for streams we no longer track, to keep the table in sync.
        let headers = self.decoder.decode(&pb.block).map_err(|e| ClientError::Protocol(e.to_string()))?;
        if pb.push {
            return Ok(());
        }
        let Some(s) = self.streams.get_mut(&pb.stream) else { return Ok(()) };
        let status = headers.iter().find(|(k, _)| k == ":status").and_then(|(_, v)| v.parse::<u16>().ok());
        match status {
            // Informational responses (103 Early Hints) are not the final response.
            Some(code) if (100..200).contains(&code) => {}
            Some(code) if s.status.is_none() => {
                s.status = Some(code);
                s.headers = headers.into_iter().filter(|(k, _)| !k.starts_with(':')).collect();
            }
            _ => {} // trailers
        }
        if pb.end_stream {
            s.done = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_header_layout() {
        let mut out = Vec::new();
        frame(&mut out, WINDOW_UPDATE, 0, 3, &[0, 0, 1, 0]);
        assert_eq!(out, [0, 0, 4, 8, 0, 0, 0, 0, 3, 0, 0, 1, 0]);
    }

    #[test]
    fn padding_is_validated() {
        assert_eq!(Inner::strip_padding(PADDED, &[2, b'a', b'b', 0, 0]).unwrap(), b"ab");
        assert!(Inner::strip_padding(PADDED, &[9, b'a']).is_err());
        assert!(Inner::strip_padding(PADDED, &[]).is_err());
    }
}
