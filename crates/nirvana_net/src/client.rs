//! The engine's own HTTP client: HTTP/1.1 with keep-alive and HTTP/2 (negotiated with
//! ALPN), a shared connection pool, redirects, `gzip` / `deflate` / `br` decoding and
//! per-phase deadlines. TLS comes from `tls`; everything above it is ours.

use crate::h1;
use crate::h2::H2Conn;
use crate::tls::{self, Stream};
use nirvana_url::Url;
use std::collections::HashMap;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    BadUrl(String),
    /// DNS lookup failed or timed out.
    Resolve(String),
    /// No address accepted a TCP connection.
    Connect(String),
    Tls(String),
    Timeout,
    Io(String),
    Protocol(String),
    BodyTooLarge,
    TooManyRedirects,
    /// The response body ended early (internal: becomes a partial body).
    Truncated,
    /// A pooled connection turned out to be closed; the request was not processed.
    Stale,
}

impl ClientError {
    pub(crate) fn io(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }

    /// Failures that happened before the server could have seen the request.
    pub fn is_connect_failure(&self) -> bool {
        matches!(self, Self::Resolve(_) | Self::Connect(_))
    }
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadUrl(s) => write!(f, "bad URL: {s}"),
            Self::Resolve(s) => write!(f, "dns: {s}"),
            Self::Connect(s) => write!(f, "connect: {s}"),
            Self::Tls(s) => f.write_str(s),
            Self::Timeout => f.write_str("timed out"),
            Self::Io(s) => write!(f, "io: {s}"),
            Self::Protocol(s) => write!(f, "protocol: {s}"),
            Self::BodyTooLarge => f.write_str("response body exceeds limit"),
            Self::TooManyRedirects => f.write_str("too many redirects"),
            Self::Truncated => f.write_str("response truncated"),
            Self::Stale => f.write_str("connection closed by server"),
        }
    }
}

/// Which address families to connect over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpFamily {
    Ipv4Only,
    Any,
}

/// Rewrites the address a redirect points to before it is followed (for example to strip
/// tracking parameters from a navigation). Applied only to hops that are sent as GET.
#[derive(Clone)]
pub struct RedirectRewrite(pub Arc<dyn Fn(&Url) -> Url + Send + Sync>);

impl std::fmt::Debug for RedirectRewrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RedirectRewrite")
    }
}

/// Per-request limits.
#[derive(Debug, Clone)]
pub struct Options {
    pub family: IpFamily,
    pub resolve_timeout: Duration,
    pub connect_timeout: Duration,
    /// Time allowed for the response head to arrive.
    pub response_timeout: Duration,
    /// Deadline for the whole exchange, redirects included.
    pub total_timeout: Duration,
    pub body_limit: usize,
    pub max_redirects: u32,
    /// Rewrites each GET redirect target before it is followed.
    pub redirect_rewrite: Option<RedirectRewrite>,
}

/// A decoded response.
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    /// Lowercase names, in received order.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// URL of the final response after redirects.
    pub url: String,
    /// Whether the response came over HTTP/2.
    pub http2: bool,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

const IDLE_H1: Duration = Duration::from_secs(30);
const IDLE_H2: Duration = Duration::from_secs(60);
const DNS_TTL: Duration = Duration::from_secs(60);

/// Connection pool and DNS cache shared by every request in the process.
pub struct Client {
    h1_idle: Mutex<HashMap<String, Vec<h1::Conn>>>,
    h2: Mutex<HashMap<String, Arc<H2Conn>>>,
    dns_cache: crate::dns_prefetch::DnsPrefetchCache,
    /// Origins whose server did not pick `h2`, so the next connection skips ALPN probing.
    http1_only: Mutex<std::collections::HashSet<String>>,
}

impl Default for Client {
    fn default() -> Self {
        Self {
            h1_idle: Mutex::new(HashMap::new()),
            h2: Mutex::new(HashMap::new()),
            dns_cache: crate::dns_prefetch::DnsPrefetchCache::new(
                crate::dns_prefetch::DnsCacheConfig::default(),
            ),
            http1_only: Mutex::new(std::collections::HashSet::new()),
        }
    }
}

/// The process-wide client.
pub fn shared() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(Client::default)
}

fn h2_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("NIRVANA_HTTP1").map_or(true, |v| v.is_empty() || v == "0"))
}

struct Target {
    https: bool,
    host: String,
    port: u16,
    authority: String,
    path: String,
    key: String,
}

fn target(url: &Url) -> Result<Target, ClientError> {
    let https = match url.scheme() {
        "https" => true,
        "http" => false,
        s => return Err(ClientError::BadUrl(format!("unsupported scheme {s}"))),
    };
    let host = url.host().filter(|h| !h.is_empty()).ok_or_else(|| ClientError::BadUrl("missing host".into()))?.to_string();
    let default = if https { 443 } else { 80 };
    let port = if url.port() == 0 { default } else { url.port() };
    let authority = if port == default { host.clone() } else { format!("{host}:{port}") };
    let mut path = if url.path().is_empty() { "/".to_string() } else { url.path().to_string() };
    if let Some(q) = url.query() {
        path.push('?');
        path.push_str(q);
    }
    let key = format!("{}://{host}:{port}", if https { "https" } else { "http" });
    Ok(Target { https, host, port, authority, path, key })
}

fn idempotent(method: &str) -> bool {
    matches!(method, "GET" | "HEAD" | "OPTIONS" | "PUT" | "DELETE" | "TRACE")
}

impl Client {
    /// Performs a request, following redirects, and decodes the body. With
    /// `NIRVANA_NET_TRACE=1` every request is logged to stderr with its protocol and timing.
    pub fn send(&self, method: &str, url: &Url, headers: &[(String, String)], body: Option<Vec<u8>>, opts: &Options) -> Result<Reply, ClientError> {
        static TRACE: OnceLock<bool> = OnceLock::new();
        if !*TRACE.get_or_init(|| std::env::var("NIRVANA_NET_TRACE").is_ok_and(|v| v == "1")) {
            return self.send_traced(method, url, headers, body, opts);
        }
        static START: OnceLock<Instant> = OnceLock::new();
        let start = *START.get_or_init(Instant::now);
        let t = Instant::now();
        let r = self.send_traced(method, url, headers, body, opts);
        let at = t.duration_since(start).as_millis();
        match &r {
            Ok(rep) => eprintln!(
                "NET @{at} {method} {} {} {} {}B {}ms",
                url.as_str(),
                rep.status,
                if rep.http2 { "h2" } else { "h1" },
                rep.body.len(),
                t.elapsed().as_millis()
            ),
            Err(e) => eprintln!("NET @{at} {method} {} ERR {e} {}ms", url.as_str(), t.elapsed().as_millis()),
        }
        r
    }

    fn send_traced(&self, method: &str, url: &Url, headers: &[(String, String)], body: Option<Vec<u8>>, opts: &Options) -> Result<Reply, ClientError> {
        let deadline = Instant::now() + opts.total_timeout;
        let mut method = method.to_ascii_uppercase();
        let mut url = url.clone();
        let mut headers = headers.to_vec();
        let mut body = body;
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept-encoding")) {
            headers.push(("Accept-Encoding".into(), "gzip, deflate, br, zstd".into()));
        }
        // Set-Cookie headers from same-host redirect hops (login and consent flows).
        let mut hop_cookies: Vec<(String, (String, String))> = Vec::new();
        for _ in 0..=opts.max_redirects {
            let t = target(&url)?;
            let mut reply = self.send_once(&method, &t, &headers, body.as_deref(), opts, deadline)?;
            let location = reply.header("location").map(str::to_string);
            if let (301 | 302 | 303 | 307 | 308, Some(loc)) = (reply.status, location) {
                let next = url.join(&loc).map_err(|e| ClientError::BadUrl(format!("{e:?}")))?;
                if matches!(next.scheme(), "http" | "https") {
                    for (k, v) in &reply.headers {
                        if k == "set-cookie" {
                            hop_cookies.push((t.host.clone(), (k.clone(), v.clone())));
                        }
                    }
                    if reply.status == 303 || (matches!(reply.status, 301 | 302) && method == "POST") {
                        if method != "HEAD" {
                            method = "GET".into();
                        }
                        body = None;
                        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
                    }
                    let next = match &opts.redirect_rewrite {
                        Some(rewrite) if method == "GET" => (rewrite.0)(&next),
                        _ => next,
                    };
                    // Credentials never follow a redirect to another host.
                    if next.host() != url.host() {
                        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("cookie") && !k.eq_ignore_ascii_case("authorization"));
                    }
                    url = next;
                    continue;
                }
            }
            reply.body = decode_body(&reply.headers, std::mem::take(&mut reply.body), opts.body_limit)?;
            let final_host = t.host;
            let mut extra: Vec<(String, String)> =
                hop_cookies.into_iter().filter(|(h, _)| *h == final_host).map(|(_, kv)| kv).collect();
            if !extra.is_empty() {
                extra.append(&mut reply.headers);
                reply.headers = extra;
            }
            reply.url = url.as_str();
            return Ok(reply);
        }
        Err(ClientError::TooManyRedirects)
    }

    fn send_once(&self, method: &str, t: &Target, headers: &[(String, String)], body: Option<&[u8]>, opts: &Options, deadline: Instant) -> Result<Reply, ClientError> {
        let head_deadline = deadline.min(Instant::now() + opts.response_timeout + opts.connect_timeout);
        // 1. An existing HTTP/2 connection to this origin.
        if let Some(conn) = self.h2_get(&t.key) {
            match self.h2_exchange(&conn, method, t, headers, body, opts, deadline) {
                Err(ClientError::Stale) => self.h2_drop(&t.key, &conn),
                other => return other,
            }
        }
        // 2. An idle HTTP/1.1 connection.
        while let Some(mut conn) = self.h1_take(&t.key) {
            match self.h1_exchange(&mut conn, method, t, headers, body, opts, deadline) {
                Err(ClientError::Stale) => continue,
                other => {
                    return other.map(|(reply, keep)| {
                        if keep {
                            self.h1_put(&t.key, conn);
                        }
                        reply
                    });
                }
            }
        }
        // 3. A new connection.
        let (stream, is_h2) = self.connect(t, opts, head_deadline)?;
        if is_h2 {
            let conn = Arc::new(H2Conn::handshake(stream)?);
            self.h2.lock().unwrap_or_else(|p| p.into_inner()).insert(t.key.clone(), conn.clone());
            return match self.h2_exchange(&conn, method, t, headers, body, opts, deadline) {
                Err(ClientError::Stale) if idempotent(method) => {
                    self.h2_drop(&t.key, &conn);
                    Err(ClientError::Io("HTTP/2 connection failed".into()))
                }
                other => other,
            };
        }
        if t.https && h2_enabled() {
            self.http1_only.lock().unwrap_or_else(|p| p.into_inner()).insert(t.key.clone());
        }
        let mut conn = h1::Conn::new(stream);
        let (reply, keep) = match self.h1_exchange(&mut conn, method, t, headers, body, opts, deadline) {
            Err(ClientError::Stale) => Err(ClientError::Io("connection closed".into())),
            r => r,
        }?;
        if keep {
            self.h1_put(&t.key, conn);
        }
        Ok(reply)
    }

    #[allow(clippy::too_many_arguments)]
    fn h2_exchange(&self, conn: &H2Conn, method: &str, t: &Target, headers: &[(String, String)], body: Option<&[u8]>, opts: &Options, deadline: Instant) -> Result<Reply, ClientError> {
        let scheme = if t.https { "https" } else { "http" };
        let r = conn.request(method, scheme, &t.authority, &t.path, headers, body, deadline, opts.body_limit)?;
        Ok(Reply { status: r.status, headers: r.headers, body: r.body, url: String::new(), http2: true })
    }

    #[allow(clippy::too_many_arguments)]
    fn h1_exchange(&self, conn: &mut h1::Conn, method: &str, t: &Target, headers: &[(String, String)], body: Option<&[u8]>, opts: &Options, deadline: Instant) -> Result<(Reply, bool), ClientError> {
        let head_deadline = deadline.min(Instant::now() + opts.response_timeout);
        h1::send_request(conn, method, &t.path, &t.authority, headers, body, deadline)?;
        let r = h1::read_response(conn, method, head_deadline, opts.body_limit, deadline);
        let (head, body, keep) = match r {
            Err(ClientError::Stale) if !idempotent(method) => return Err(ClientError::Io("connection closed by server".into())),
            r => r?,
        };
        conn.reused = true;
        conn.idle_since = Instant::now();
        Ok((Reply { status: head.status, headers: head.headers, body, url: String::new(), http2: false }, keep))
    }

    fn h2_get(&self, key: &str) -> Option<Arc<H2Conn>> {
        let mut map = self.h2.lock().unwrap_or_else(|p| p.into_inner());
        let conn = map.get(key)?.clone();
        let idle = conn.last_used.lock().map(|t| t.elapsed()).unwrap_or(IDLE_H2);
        if conn.is_dead() || idle >= IDLE_H2 || !conn.usable() {
            if conn.is_dead() || idle >= IDLE_H2 {
                map.remove(key);
            }
            return None;
        }
        Some(conn)
    }

    fn h2_drop(&self, key: &str, conn: &Arc<H2Conn>) {
        let mut map = self.h2.lock().unwrap_or_else(|p| p.into_inner());
        if map.get(key).is_some_and(|c| Arc::ptr_eq(c, conn)) {
            map.remove(key);
        }
    }

    fn h1_take(&self, key: &str) -> Option<h1::Conn> {
        let mut map = self.h1_idle.lock().unwrap_or_else(|p| p.into_inner());
        let list = map.get_mut(key)?;
        while let Some(c) = list.pop() {
            if c.idle_since.elapsed() < IDLE_H1 {
                return Some(c);
            }
        }
        None
    }

    fn h1_put(&self, key: &str, conn: h1::Conn) {
        let mut map = self.h1_idle.lock().unwrap_or_else(|p| p.into_inner());
        let list = map.entry(key.to_string()).or_default();
        if list.len() < 6 {
            list.push(conn);
        }
    }

    /// Exposes the shared `DnsPrefetchCache` for speculative pre-navigation warming.
    pub fn dns_cache(&self) -> &crate::dns_prefetch::DnsPrefetchCache {
        &self.dns_cache
    }

    /// Enqueues a background DNS lookup for `host` if not already cached.
    pub fn prefetch_dns(&self, host: &str) {
        let now_ms = crate::dns_prefetch::now_millis();
        if self.dns_cache.enqueue_dns_prefetch(host, now_ms) {
            let host_owned = host.to_string();
            let cache = &self.dns_cache;
            if let Ok(iter) = format!("{host_owned}:443").to_socket_addrs() {
                let ips: Vec<std::net::IpAddr> = iter.map(|sa| sa.ip()).collect();
                if !ips.is_empty() {
                    cache.insert(
                        &host_owned,
                        ips,
                        DNS_TTL.as_millis() as u64,
                        crate::dns_prefetch::DnsSource::System,
                        Vec::new(),
                        crate::dns_prefetch::now_millis(),
                    );
                }
            }
            let _ = cache.pop_dns_prefetch();
        }
    }

    fn resolve(&self, host: &str, port: u16, opts: &Options) -> Result<Vec<SocketAddr>, ClientError> {
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
            return Ok(vec![SocketAddr::new(ip, port)]);
        }
        let now_ms = crate::dns_prefetch::now_millis();
        match self.dns_cache.lookup(bare, port, now_ms) {
            crate::dns_prefetch::DnsLookupResult::Hit { addrs, .. }
            | crate::dns_prefetch::DnsLookupResult::HitNeedsRefresh { addrs, .. }
                if !addrs.is_empty() =>
            {
                return Ok(addrs);
            }
            _ => {}
        }
        let key = format!("{bare}:{port}");
        // The system resolver has no timeout of its own: run it on a helper thread.
        let (tx, rx) = mpsc::channel();
        let name = key;
        std::thread::spawn(move || {
            let _ = tx.send(name.to_socket_addrs().map(|a| a.collect::<Vec<_>>()));
        });
        let addrs = match rx.recv_timeout(opts.resolve_timeout) {
            Ok(Ok(a)) if !a.is_empty() => a,
            Ok(Ok(_)) => {
                self.dns_cache.insert_negative(
                    bare,
                    crate::dns_prefetch::NegativeDnsReason::NxDomain,
                    crate::dns_prefetch::now_millis(),
                );
                return Err(ClientError::Resolve(format!("{bare}: no addresses")));
            }
            Ok(Err(e)) => {
                self.dns_cache.insert_negative(
                    bare,
                    crate::dns_prefetch::NegativeDnsReason::ServFail,
                    crate::dns_prefetch::now_millis(),
                );
                return Err(ClientError::Resolve(format!("{bare}: {e}")));
            }
            Err(_) => {
                self.dns_cache.insert_negative(
                    bare,
                    crate::dns_prefetch::NegativeDnsReason::Timeout,
                    crate::dns_prefetch::now_millis(),
                );
                return Err(ClientError::Resolve(format!("{bare}: timed out")));
            }
        };
        let ips: Vec<std::net::IpAddr> = addrs.iter().map(SocketAddr::ip).collect();
        self.dns_cache.insert(
            bare,
            ips,
            DNS_TTL.as_millis() as u64,
            crate::dns_prefetch::DnsSource::System,
            Vec::new(),
            crate::dns_prefetch::now_millis(),
        );
        Ok(addrs)
    }

    fn connect(&self, t: &Target, opts: &Options, deadline: Instant) -> Result<(Stream, bool), ClientError> {
        // Through the network's proxy: a CONNECT tunnel, with TLS to the site inside it.
        if let Some(proxy) = crate::proxy::proxy_for(&t.host) {
            let offer_h2 = h2_enabled() && !self.http1_only.lock().unwrap_or_else(|p| p.into_inner()).contains(&t.key);
            let connect_by = Instant::now() + opts.connect_timeout;
            let tcp = crate::proxy::connect_tunnel(&proxy, &t.host, t.port, connect_by.min(deadline)).map_err(ClientError::Connect)?;
            if !t.https {
                return Ok((Stream::Plain(tcp), false));
            }
            let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(500));
            let _ = tcp.set_read_timeout(Some(left));
            let _ = tcp.set_write_timeout(Some(left));
            return tls::connect(&t.host, tcp, offer_h2).map_err(ClientError::Tls);
        }
        let addrs = self.resolve(&t.host, t.port, opts)?;
        let candidates: Vec<SocketAddr> = match opts.family {
            IpFamily::Ipv4Only => addrs.into_iter().filter(SocketAddr::is_ipv4).collect(),
            IpFamily::Any => addrs,
        };
        if candidates.is_empty() {
            return Err(ClientError::Resolve(format!("{}: no usable address", t.host)));
        }
        let offer_h2 = h2_enabled() && !self.http1_only.lock().unwrap_or_else(|p| p.into_inner()).contains(&t.key);

        // RFC 8305 Happy Eyeballs: when both IPv6 and IPv4 exist under `IpFamily::Any`, race
        // the top IPv6 address against the top IPv4 address with a 200 ms stagger so whichever
        // family finishes TCP + TLS first wins without multi-second blackhole or throttle stalls.
        let v6_first = candidates.iter().find(|a| a.is_ipv6()).copied();
        let v4_first = candidates.iter().find(|a| a.is_ipv4()).copied();
        if opts.family == IpFamily::Any
            && let (Some(a6), Some(a4)) = (v6_first, v4_first)
        {
            let (tx, rx) = mpsc::channel::<Result<(Stream, bool), ClientError>>();
            let spawn_attempt = |addr: SocketAddr, tx: mpsc::Sender<Result<(Stream, bool), ClientError>>| {
                let host = t.host.clone();
                let https = t.https;
                let left = deadline.saturating_duration_since(Instant::now());
                let cto = opts.connect_timeout.min(left).max(Duration::from_millis(250));
                let tto = left.max(Duration::from_millis(500));
                std::thread::spawn(move || {
                    let _ = tx.send(connect_one(addr, &host, https, offer_h2, cto, tto));
                });
            };
            spawn_attempt(a6, tx.clone());
            if let Ok(Ok(conn)) = rx.recv_timeout(Duration::from_millis(200)) {
                return Ok(conn);
            }
            spawn_attempt(a4, tx);
            let mut last_err: Option<ClientError> = None;
            let mut pending = 2usize;
            while pending > 0 {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                match rx.recv_timeout(left) {
                    Ok(Ok(conn)) => return Ok(conn),
                    Ok(Err(e)) => {
                        last_err = Some(e);
                        pending -= 1;
                    }
                    Err(_) => break,
                }
            }
            for addr in candidates.iter().filter(|&&a| a != a6 && a != a4).take(2) {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                match connect_one(*addr, &t.host, t.https, offer_h2, opts.connect_timeout.min(left), left.max(Duration::from_millis(500))) {
                    Ok(conn) => return Ok(conn),
                    Err(e) => last_err = Some(e),
                }
            }
            return Err(last_err.unwrap_or(ClientError::Timeout));
        }

        let mut last = String::from("no address");
        let mut last_err = None;
        for addr in candidates.iter().take(4) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ClientError::Timeout);
            }
            match connect_one(
                *addr,
                &t.host,
                t.https,
                offer_h2,
                opts.connect_timeout.min(left),
                left.max(Duration::from_millis(500)),
            ) {
                Ok(res) => return Ok(res),
                Err(e) => {
                    last = format!("{addr}: {e}");
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or(ClientError::Connect(last)))
    }
}

fn connect_one(
    addr: SocketAddr,
    host: &str,
    https: bool,
    offer_h2: bool,
    connect_timeout: Duration,
    tls_timeout: Duration,
) -> Result<(Stream, bool), ClientError> {
    let tcp = TcpStream::connect_timeout(&addr, connect_timeout)
        .map_err(|e| ClientError::Connect(format!("{addr}: {e}")))?;
    let _ = tcp.set_nodelay(true);
    if !https {
        return Ok((Stream::Plain(tcp), false));
    }
    let _ = tcp.set_read_timeout(Some(tls_timeout));
    let _ = tcp.set_write_timeout(Some(tls_timeout));
    tls::connect(host, tcp, offer_h2).map_err(ClientError::Tls)
}

/// Decodes `Content-Encoding` (possibly a list, applied in order).
pub fn decode_body(headers: &[(String, String)], body: Vec<u8>, limit: usize) -> Result<Vec<u8>, ClientError> {
    let Some(enc) = headers.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("content-encoding")).map(|(_, v)| v.to_ascii_lowercase()) else {
        return Ok(body);
    };
    if body.is_empty() {
        return Ok(body);
    }
    let mut data = body;
    for coding in enc.split(',').map(str::trim).rev() {
        data = match coding {
            "gzip" | "x-gzip" => gunzip(&data, limit)?,
            "deflate" => inflate_any(&data, limit)?,
            "br" => brotli(&data, limit)?,
            "zstd" => crate::chrome_net_zstd::decode_zstd(&data, limit).map_err(|e| bad(&format!("zstd: {e}")))?,
            _ => data, // identity and unknown codings pass through
        };
    }
    Ok(data)
}

fn bad(what: &str) -> ClientError {
    ClientError::Protocol(format!("content decoding failed: {what}"))
}

/// RFC 1952. A stream cut short keeps whatever decoded, like a partial download.
fn gunzip(data: &[u8], limit: usize) -> Result<Vec<u8>, ClientError> {
    use nirvana_core::inflate::{inflate_into, InflateError};
    let mut out = Vec::with_capacity((data.len() * 4).min(limit));
    let mut pos = 0;
    while data.len() >= pos + 10 && data[pos] == 0x1F && data[pos + 1] == 0x8B {
        if data[pos + 2] != 8 {
            return Err(bad("gzip method"));
        }
        let flags = data[pos + 3];
        let mut p = pos + 10;
        if flags & 0x04 != 0 {
            let xlen = usize::from(u16::from_le_bytes([*data.get(p).ok_or_else(|| bad("gzip"))?, *data.get(p + 1).ok_or_else(|| bad("gzip"))?]));
            p += 2 + xlen;
        }
        for flag in [0x08, 0x10] {
            if flags & flag != 0 {
                while *data.get(p).ok_or_else(|| bad("gzip"))? != 0 {
                    p += 1;
                }
                p += 1;
            }
        }
        if flags & 0x02 != 0 {
            p += 2;
        }
        let member = data.get(p..).ok_or_else(|| bad("gzip header"))?;
        match inflate_into(member, &mut out, limit) {
            Ok(used) => pos = p + used + 8,
            Err(InflateError("output limit exceeded")) => return Err(ClientError::BodyTooLarge),
            Err(_) if !out.is_empty() => return Ok(out),
            Err(e) => return Err(bad(e.0)),
        }
    }
    if pos == 0 {
        return Err(bad("not gzip"));
    }
    Ok(out)
}

/// `deflate` is zlib-wrapped per the spec, but some servers send raw DEFLATE.
fn inflate_any(data: &[u8], limit: usize) -> Result<Vec<u8>, ClientError> {
    use nirvana_core::inflate::{inflate_into, zlib_decompress_into, InflateError};
    let mut out = Vec::new();
    let r = zlib_decompress_into(data, &mut out, limit);
    match r {
        Ok(()) => Ok(out),
        Err(InflateError("output limit exceeded")) => Err(ClientError::BodyTooLarge),
        Err(_) if !out.is_empty() => Ok(out),
        Err(_) => {
            out.clear();
            match inflate_into(data, &mut out, limit) {
                Ok(_) => Ok(out),
                Err(InflateError("output limit exceeded")) => Err(ClientError::BodyTooLarge),
                Err(_) if !out.is_empty() => Ok(out),
                Err(e) => Err(bad(e.0)),
            }
        }
    }
}

/// RFC 7932, with the engine's own decoder. A stream cut short keeps what decoded.
fn brotli(data: &[u8], limit: usize) -> Result<Vec<u8>, ClientError> {
    use nirvana_core::brotli::{decompress_into, LIMIT_EXCEEDED};
    let mut out = Vec::with_capacity((data.len() * 4).min(limit));
    match decompress_into(data, &mut out, limit) {
        Ok(()) => Ok(out),
        Err(LIMIT_EXCEEDED) => Err(ClientError::BodyTooLarge),
        Err(_) if !out.is_empty() => Ok(out),
        Err(e) => Err(bad(e.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gzip_member_with_name_decodes() {
        // python: gzip.compress(b"hello hello hello", mtime=0) with FNAME "a" added.
        let mut g = vec![0x1F, 0x8B, 8, 0x08, 0, 0, 0, 0, 0, 0xFF, b'a', 0];
        let raw = [0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x57, 0xC8, 0x40, 0x90, 0x00];
        g.extend_from_slice(&raw);
        g.extend_from_slice(&[0; 8]);
        assert_eq!(gunzip(&g, 1 << 20).unwrap(), b"hello hello hello");
        // Truncated trailer still yields the data.
        assert_eq!(gunzip(&g[..g.len() - 8], 1 << 20).unwrap(), b"hello hello hello");
        assert_eq!(gunzip(&g, 5), Err(ClientError::BodyTooLarge));
    }

    #[test]
    fn deflate_accepts_zlib_and_raw() {
        let raw = [0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x57, 0xC8, 0x40, 0x90, 0x00];
        assert_eq!(inflate_any(&raw, 1 << 20).unwrap(), b"hello hello hello");
        let z = [0x78, 0x9C, 0x4B, 0x4C, 0x84, 0x01, 0x00, 0x14, 0xE1, 0x03, 0xCB];
        assert_eq!(inflate_any(&z, 1 << 20).unwrap(), b"aaaaaaaaaa");
    }

    #[test]
    fn targets_have_default_ports_and_paths() {
        let t = target(&Url::parse("https://Example.org/a/b?x=1#frag").unwrap()).unwrap();
        assert_eq!((t.port, t.path.as_str(), t.authority.as_str()), (443, "/a/b?x=1", "example.org"));
        let t = target(&Url::parse("http://h:8080").unwrap()).unwrap();
        assert_eq!((t.port, t.path.as_str(), t.authority.as_str()), (8080, "/", "h:8080"));
        assert!(target(&Url::parse("ftp://h/").unwrap()).is_err());
    }
}
