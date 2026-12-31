//! The engine's own HTTP client against in-process servers: HTTP/1.1 framing, keep-alive,
//! stale-connection retry, redirects, content decoding and limits; and HTTP/2 framing,
//! HPACK, multiplexing, flow control and GOAWAY over a scripted server.

use nirvana_net::client::{Client, ClientError, IpFamily, Options};
use nirvana_net::h2::H2Conn;
use nirvana_net::hpack;
use nirvana_net::tls::Stream;
use nirvana_url::Url;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn opts() -> Options {
    Options {
        family: IpFamily::Any,
        resolve_timeout: Duration::from_secs(2),
        connect_timeout: Duration::from_secs(2),
        response_timeout: Duration::from_secs(3),
        total_timeout: Duration::from_secs(5),
        body_limit: 1 << 20,
        max_redirects: 5,
        redirect_rewrite: None,
    }
}

/// Reads one request head (and a Content-Length body) from a raw socket.
fn read_request(s: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if s.read(&mut b).ok()? == 0 {
            return None;
        }
        buf.push(b[0]);
    }
    let head = String::from_utf8_lossy(&buf).to_string();
    let len = head
        .lines()
        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).ok()?;
    Some((head, body))
}

/// Serves each connection with `handler(request_index_on_conn, head, body) -> (reply, close)`.
fn serve<F>(handler: F) -> (u16, Arc<AtomicUsize>)
where
    F: Fn(usize, &str, &[u8]) -> (Vec<u8>, bool) + Send + Sync + 'static,
{
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let conns = Arc::new(AtomicUsize::new(0));
    let c2 = conns.clone();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            c2.fetch_add(1, Ordering::SeqCst);
            let h = handler.clone();
            std::thread::spawn(move || {
                let mut i = 0;
                while let Some((head, body)) = read_request(&mut s) {
                    let (reply, close) = h(i, &head, &body);
                    let _ = s.write_all(&reply);
                    i += 1;
                    if close {
                        break;
                    }
                }
            });
        }
    });
    (port, conns)
}

fn url(port: u16, path: &str) -> Url {
    Url::parse(&format!("http://127.0.0.1:{port}{path}")).unwrap()
}

#[test]
fn chunked_body_and_keep_alive_reuse() {
    let (port, conns) = serve(|_, _, _| {
        (b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/plain\r\n\r\n5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nX-Trailer: y\r\n\r\n".to_vec(), false)
    });
    let c = Client::default();
    for _ in 0..3 {
        let r = c.send("GET", &url(port, "/"), &[], None, &opts()).unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"hello world"[..]));
        assert!(!r.http2);
    }
    assert_eq!(conns.load(Ordering::SeqCst), 1, "keep-alive connection reused");
}

#[test]
fn stale_pooled_connection_is_retried_transparently() {
    // The server answers one request per connection and closes without saying so.
    let (port, conns) = serve(|_, _, _| (b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec(), true));
    let c = Client::default();
    for _ in 0..3 {
        assert_eq!(c.send("GET", &url(port, "/"), &[], None, &opts()).unwrap().body, b"ok");
    }
    assert_eq!(conns.load(Ordering::SeqCst), 3);
}

#[test]
fn redirects_switch_post_to_get_and_report_final_url() {
    let (port, _) = serve(|_, head, body| {
        if head.starts_with("POST /login") {
            assert_eq!(body, b"a=1");
            (b"HTTP/1.1 302 Found\r\nLocation: /home?x=1\r\nSet-Cookie: sid=42\r\nContent-Length: 0\r\n\r\n".to_vec(), false)
        } else {
            assert!(head.starts_with("GET /home?x=1 HTTP/1.1"), "{head}");
            assert!(!head.to_ascii_lowercase().contains("content-type"));
            (b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nhome".to_vec(), false)
        }
    });
    let headers = vec![("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string())];
    let r = Client::default().send("POST", &url(port, "/login"), &headers, Some(b"a=1".to_vec()), &opts()).unwrap();
    assert_eq!((r.status, r.body.as_slice()), (200, &b"home"[..]));
    assert_eq!(r.url, format!("http://127.0.0.1:{port}/home?x=1"));
    // The same-host hop's cookie is kept for the caller's cookie jar.
    assert_eq!(r.header("set-cookie"), Some("sid=42"));
}

#[test]
fn redirect_loops_stop() {
    let (port, _) = serve(|_, _, _| (b"HTTP/1.1 301 Moved\r\nLocation: /again\r\nContent-Length: 0\r\n\r\n".to_vec(), false));
    assert_eq!(Client::default().send("GET", &url(port, "/"), &[], None, &opts()).unwrap_err(), ClientError::TooManyRedirects);
}

fn gzip_stored(data: &[u8]) -> Vec<u8> {
    let mut g = vec![0x1F, 0x8B, 8, 0, 0, 0, 0, 0, 0, 0xFF];
    let len = data.len() as u16;
    g.push(0x01); // final stored block
    g.extend_from_slice(&len.to_le_bytes());
    g.extend_from_slice(&(!len).to_le_bytes());
    g.extend_from_slice(data);
    g.extend_from_slice(&[0; 4]); // CRC (not checked)
    g.extend_from_slice(&u32::from(len).to_le_bytes());
    g
}

#[test]
fn gzip_bodies_are_decoded_and_accept_encoding_sent() {
    let (port, _) = serve(|_, head, _| {
        assert!(head.to_ascii_lowercase().contains("accept-encoding: gzip, deflate, br"), "{head}");
        let body = gzip_stored(b"<html>compressed</html>");
        let mut r = format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        r.extend_from_slice(&body);
        (r, false)
    });
    let r = Client::default().send("GET", &url(port, "/"), &[], None, &opts()).unwrap();
    assert_eq!(r.body, b"<html>compressed</html>");
}

#[test]
fn early_close_returns_partial_body_and_limits_apply() {
    let (port, _) = serve(|_, head, _| {
        if head.starts_with("GET /big") {
            (format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", 3 << 20).into_bytes(), true)
        } else {
            (b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nonly part".to_vec(), true)
        }
    });
    let c = Client::default();
    assert_eq!(c.send("GET", &url(port, "/part"), &[], None, &opts()).unwrap().body, b"only part");
    assert_eq!(c.send("GET", &url(port, "/big"), &[], None, &opts()).unwrap_err(), ClientError::BodyTooLarge);
}

#[test]
fn interim_responses_and_close_delimited_bodies() {
    let (port, _) = serve(|_, _, _| {
        (b"HTTP/1.1 103 Early Hints\r\nLink: </a.css>\r\n\r\nHTTP/1.1 200 OK\r\nConnection: close\r\n\r\nuntil close".to_vec(), true)
    });
    let r = Client::default().send("GET", &url(port, "/"), &[], None, &opts()).unwrap();
    assert_eq!((r.status, r.body.as_slice()), (200, &b"until close"[..]));
}

#[test]
fn unresponsive_server_times_out_on_schedule() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let _held: Vec<TcpStream> = l.incoming().take(1).filter_map(Result::ok).collect();
        std::thread::sleep(Duration::from_secs(10));
    });
    let mut o = opts();
    o.response_timeout = Duration::from_millis(300);
    o.total_timeout = Duration::from_millis(600);
    let t = Instant::now();
    assert_eq!(Client::default().send("GET", &url(port, "/"), &[], None, &o).unwrap_err(), ClientError::Timeout);
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
}

// ---------------------------------------------------------------------------------------
// HTTP/2 against a scripted server on a plain socket (ALPN is TLS's job; framing is ours).

fn frame(ty: u8, flags: u8, sid: u32, payload: &[u8]) -> Vec<u8> {
    let n = payload.len() as u32;
    let mut f = vec![(n >> 16) as u8, (n >> 8) as u8, n as u8, ty, flags];
    f.extend_from_slice(&sid.to_be_bytes());
    f.extend_from_slice(payload);
    f
}

fn read_frame(s: &mut TcpStream) -> Option<(u8, u8, u32, Vec<u8>)> {
    let mut h = [0u8; 9];
    s.read_exact(&mut h).ok()?;
    let len = (usize::from(h[0]) << 16) | (usize::from(h[1]) << 8) | usize::from(h[2]);
    let mut p = vec![0u8; len];
    s.read_exact(&mut p).ok()?;
    Some((h[3], h[4], u32::from_be_bytes([h[5], h[6], h[7], h[8]]) & 0x7FFF_FFFF, p))
}

/// Accepts one connection, checks the preface, then lets `script` drive it.
fn h2_server<F>(script: F) -> H2Conn
where
    F: FnOnce(&mut TcpStream) + Send + 'static,
{
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut preface = [0u8; 24];
        s.read_exact(&mut preface).unwrap();
        assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
        s.write_all(&frame(0x4, 0, 0, &[])).unwrap(); // server SETTINGS
        script(&mut s);
        std::thread::sleep(Duration::from_millis(200));
    });
    let tcp = TcpStream::connect(addr).unwrap();
    H2Conn::handshake(Stream::Plain(tcp)).unwrap()
}

type Headers = Vec<(String, String)>;

/// Reads frames until `n` request HEADERS arrived; returns (stream id, decoded headers, body).
fn read_requests(s: &mut TcpStream, n: usize) -> Vec<(u32, Headers, Vec<u8>)> {
    let mut dec = hpack::Decoder::new(4096);
    let mut out: Vec<(u32, Headers, Vec<u8>, bool)> = Vec::new();
    let mut block: Vec<u8> = Vec::new();
    while out.iter().filter(|r| r.3).count() < n {
        let (ty, flags, sid, p) = read_frame(s).expect("frame");
        match ty {
            0x1 | 0x9 => {
                block.extend_from_slice(&p);
                if flags & 0x4 != 0 {
                    let h = dec.decode(&block).unwrap();
                    block.clear();
                    out.push((sid, h, Vec::new(), flags & 0x1 != 0));
                }
            }
            0x0 => {
                let r = out.iter_mut().find(|r| r.0 == sid).unwrap();
                r.2.extend_from_slice(&p);
                r.3 |= flags & 0x1 != 0;
            }
            _ => {}
        }
    }
    out.into_iter().map(|(a, b, c, _)| (a, b, c)).collect()
}

fn response_headers(status: &str, extra: &[(&str, &str)]) -> Vec<u8> {
    let mut list = vec![(":status", status)];
    list.extend_from_slice(extra);
    hpack::Encoder.encode(list)
}

#[test]
fn h2_multiplexes_concurrent_requests_on_one_connection() {
    let conn = Arc::new(h2_server(|s| {
        let reqs = read_requests(s, 3);
        // Answer in reverse order, interleaving DATA frames of different streams.
        for (sid, h, _) in reqs.iter().rev() {
            let path = h.iter().find(|(k, _)| k == ":path").unwrap().1.clone();
            s.write_all(&frame(0x1, 0x4, *sid, &response_headers("200", &[("content-type", "text/plain")]))).unwrap();
            s.write_all(&frame(0x0, 0, *sid, b"path=")).unwrap();
            s.write_all(&frame(0x0, 0x1, *sid, path.as_bytes())).unwrap();
        }
    }));
    let deadline = Instant::now() + Duration::from_secs(5);
    let handles: Vec<_> = ["/a", "/b", "/c"]
        .into_iter()
        .map(|p| {
            let c = conn.clone();
            std::thread::spawn(move || {
                let r = c.request("GET", "https", "example.test", p, &[("User-Agent".into(), "t".into())], None, deadline, 1 << 20).unwrap();
                (r.status, String::from_utf8(r.body).unwrap(), r.headers)
            })
        })
        .collect();
    for (h, p) in handles.into_iter().zip(["/a", "/b", "/c"]) {
        let (status, body, headers) = h.join().unwrap();
        assert_eq!((status, body), (200, format!("path={p}")));
        assert!(headers.contains(&("content-type".into(), "text/plain".into())));
    }
}

#[test]
fn h2_continuation_padding_trailers_and_large_bodies() {
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    let expect = big.clone();
    let conn = h2_server(move |s| {
        let reqs = read_requests(s, 1);
        let sid = reqs[0].0;
        let (method, body) = (&reqs[0].1.iter().find(|(k, _)| k == ":method").unwrap().1, &reqs[0].2);
        assert_eq!((method.as_str(), body.as_slice()), ("POST", &b"payload"[..]));
        // Headers split across HEADERS + CONTINUATION; a 103 first; padded DATA; trailers.
        s.write_all(&frame(0x1, 0x4, sid, &response_headers("103", &[]))).unwrap();
        let block = response_headers("200", &[("x-long", &"v".repeat(300))]);
        s.write_all(&frame(0x1, 0, sid, &block[..100])).unwrap();
        s.write_all(&frame(0x9, 0x4, sid, &block[100..])).unwrap();
        let mut sent = 0;
        while sent < big.len() {
            let n = (big.len() - sent).min(16_000);
            let mut p = vec![3u8];
            p.extend_from_slice(&big[sent..sent + n]);
            p.extend_from_slice(&[0, 0, 0]);
            s.write_all(&frame(0x0, 0x8, sid, &p)).unwrap();
            sent += n;
        }
        s.write_all(&frame(0x1, 0x5, sid, &hpack::Encoder.encode([("x-trailer", "1")]))).unwrap();
        // The client must have opened its windows while receiving 3 MB.
        s.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        let mut saw_update = false;
        while let Some((ty, _, _, _)) = read_frame(s) {
            saw_update |= ty == 0x8;
        }
        assert!(saw_update, "client sent WINDOW_UPDATE");
    });
    let r = conn
        .request("POST", "https", "example.test", "/up", &[], Some(b"payload"), Instant::now() + Duration::from_secs(10), 8 << 20)
        .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.body.len(), expect.len());
    assert!(r.body == expect);
    assert!(r.headers.iter().any(|(k, v)| k == "x-long" && v.len() == 300));
}

#[test]
fn h2_goaway_makes_unprocessed_requests_retryable() {
    let conn = h2_server(|s| {
        let reqs = read_requests(s, 1);
        let mut p = 0u32.to_be_bytes().to_vec(); // last processed stream: none
        p.extend_from_slice(&0u32.to_be_bytes());
        s.write_all(&frame(0x7, 0, 0, &p)).unwrap();
        let _ = reqs;
    });
    let r = conn.request("GET", "https", "example.test", "/", &[], None, Instant::now() + Duration::from_secs(5), 1 << 20);
    assert_eq!(r.err(), Some(ClientError::Stale));
    assert!(!conn.usable());
}

#[test]
fn h2_body_limit_resets_the_stream() {
    let conn = h2_server(|s| {
        let sid = read_requests(s, 1)[0].0;
        s.write_all(&frame(0x1, 0x4, sid, &response_headers("200", &[]))).unwrap();
        s.write_all(&frame(0x0, 0, sid, &[0u8; 16_000])).unwrap();
        s.write_all(&frame(0x0, 0x1, sid, &[0u8; 16_000])).unwrap();
    });
    let r = conn.request("GET", "https", "example.test", "/", &[], None, Instant::now() + Duration::from_secs(5), 20_000);
    assert_eq!(r.err(), Some(ClientError::BodyTooLarge));
}
