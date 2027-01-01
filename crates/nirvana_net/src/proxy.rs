//! HTTP proxies: the network's proxy (Android's Wi-Fi proxy setting, or `HTTPS_PROXY` in
//! a desktop shell) carries the engine's connections through `CONNECT` tunnels (RFC 9110
//! §9.3.6), so pages open on networks that only reach the web through one. TLS is still
//! end to end with the site; the proxy sees only the host and port.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::RwLock;
use std::time::{Duration, Instant};

/// A proxy to tunnel through, and the hosts that go direct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyConfig {
    pub host: String,
    pub port: u16,
    /// `Proxy-Authorization` value (`Basic …`), from `user:pass@` in the proxy URL.
    pub authorization: Option<String>,
    /// Hosts reached without the proxy: exact names, `.suffix` / `*.suffix` domains,
    /// and `*` for every host (the `NO_PROXY` syntax).
    pub bypass: Vec<String>,
}

static APP_PROXY: RwLock<Option<Option<ProxyConfig>>> = RwLock::new(None);

/// Sets the proxy the app found (Android's system proxy); `None` means a direct
/// connection, overriding any environment proxy. Replaces any earlier setting.
pub fn set_proxy(config: Option<ProxyConfig>) {
    *APP_PROXY.write().unwrap_or_else(|p| p.into_inner()) = Some(config);
}

/// The proxy for a connection to `host`, if one applies: the app's setting when it made
/// one, else `HTTPS_PROXY` (or `https_proxy`) with `NO_PROXY`.
pub fn proxy_for(host: &str) -> Option<ProxyConfig> {
    let set = APP_PROXY.read().unwrap_or_else(|p| p.into_inner()).clone();
    let cfg = match set {
        Some(c) => c?,
        None => from_env()?,
    };
    (!bypassed(&cfg.bypass, host)).then_some(cfg)
}

fn from_env() -> Option<ProxyConfig> {
    let raw = ["HTTPS_PROXY", "https_proxy"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))?;
    let mut cfg = parse_proxy_url(&raw)?;
    if let Some(list) = ["NO_PROXY", "no_proxy"].iter().find_map(|k| std::env::var(k).ok()) {
        cfg.bypass = list.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    }
    Some(cfg)
}

/// `http://[user:pass@]host[:port][/]` (port 80 when absent; `https://` proxies are not
/// spoken to over TLS and are refused).
pub fn parse_proxy_url(raw: &str) -> Option<ProxyConfig> {
    let raw = raw.trim();
    let rest = match raw.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => rest,
        Some(_) => return None,
        None => raw,
    };
    let rest = rest.split('/').next()?;
    let (auth, hostport) = match rest.rsplit_once('@') {
        Some((a, h)) => (Some(a), h),
        None => (None, rest),
    };
    let (host, port) = if let Some(v6) = hostport.strip_prefix('[') {
        let (h, p) = v6.split_once(']')?;
        (h.to_string(), p.strip_prefix(':').map_or(Some(80), |p| p.parse().ok())?)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().ok()?),
            None => (hostport.to_string(), 80),
        }
    };
    if host.is_empty() {
        return None;
    }
    let authorization = auth.map(|a| format!("Basic {}", base64(&percent_decode(a))));
    Some(ProxyConfig { host, port, authorization, bypass: Vec::new() })
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for c in input.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Whether `host` goes direct under a `NO_PROXY`-style list.
pub fn bypassed(list: &[String], host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    list.iter().any(|entry| {
        let e = entry.trim().to_ascii_lowercase();
        if e == "*" {
            return true;
        }
        // An address range like 10.0.0.0/8: direct for literal addresses inside it.
        if let Some((net, bits)) = e.split_once('/') {
            return in_cidr(&host, net, bits);
        }
        let e = e.trim_start_matches("*.").trim_start_matches('.');
        let e = e.split(':').next().unwrap_or(e);
        !e.is_empty() && (host == e || host.ends_with(&format!(".{e}")))
    })
}

fn in_cidr(host: &str, net: &str, bits: &str) -> bool {
    use std::net::IpAddr;
    let (Ok(h), Ok(n), Ok(bits)) = (host.parse::<IpAddr>(), net.parse::<IpAddr>(), bits.parse::<u32>()) else {
        return false;
    };
    match (h, n) {
        (IpAddr::V4(h), IpAddr::V4(n)) if bits <= 32 => {
            let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
            u32::from(h) & mask == u32::from(n) & mask
        }
        (IpAddr::V6(h), IpAddr::V6(n)) if bits <= 128 => {
            let mask = if bits == 0 { 0 } else { u128::MAX << (128 - bits) };
            u128::from(h) & mask == u128::from(n) & mask
        }
        _ => false,
    }
}

/// Opens a tunnel to `host:port` through `proxy`: a TCP connection to the proxy, then
/// `CONNECT`; returns the stream once the proxy answers 2xx. The proxy resolves the
/// name, so no DNS lookup happens here for the site.
pub fn connect_tunnel(proxy: &ProxyConfig, host: &str, port: u16, deadline: Instant) -> Result<TcpStream, String> {
    let left = || deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(250));
    let addrs: Vec<_> = (proxy.host.as_str(), proxy.port)
        .to_socket_addrs()
        .map_err(|e| format!("proxy {}: {e}", proxy.host))?
        .collect();
    let mut last = format!("proxy {}: no address", proxy.host);
    let mut tcp = None;
    for a in addrs.iter().take(3) {
        match TcpStream::connect_timeout(a, left()) {
            Ok(s) => {
                tcp = Some(s);
                break;
            }
            Err(e) => last = format!("proxy {a}: {e}"),
        }
    }
    let mut tcp = tcp.ok_or(last)?;
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_read_timeout(Some(left()));
    let _ = tcp.set_write_timeout(Some(left()));
    let authority = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = &proxy.authorization {
        req.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    req.push_str("\r\n");
    tcp.write_all(req.as_bytes()).map_err(|e| format!("proxy: {e}"))?;
    // Read the reply head byte by byte, so nothing after it (the site's TLS) is consumed.
    let mut head = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 16 * 1024 {
            return Err("proxy: reply too long".into());
        }
        match tcp.read(&mut byte) {
            Ok(0) => return Err("proxy: closed the connection".into()),
            Ok(_) => head.push(byte[0]),
            Err(e) => return Err(format!("proxy: {e}")),
        }
    }
    let line = String::from_utf8_lossy(head.split(|&b| b == b'\n').next().unwrap_or(&[]));
    let status: u16 = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    if !(200..300).contains(&status) {
        return Err(format!("proxy refused {authority}: {}", line.trim()));
    }
    Ok(tcp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proxy_urls() {
        let p = parse_proxy_url("http://127.0.0.1:34717").unwrap();
        assert_eq!((p.host.as_str(), p.port, p.authorization.as_deref()), ("127.0.0.1", 34717, None));
        let p = parse_proxy_url("http://us%40r:p@ss@proxy.corp:3128/").unwrap();
        assert_eq!(p.authorization.as_deref(), Some("Basic dXNAcjpwQHNz"));
        assert_eq!(p.host, "proxy.corp");
        assert_eq!(parse_proxy_url("proxy.corp").unwrap().port, 80);
        assert_eq!(parse_proxy_url("http://[::1]:8080").unwrap().host, "::1");
        assert!(parse_proxy_url("socks5://h:1").is_none());
    }

    #[test]
    fn no_proxy_lists() {
        let list: Vec<String> = ["localhost", ".internal", "*.corp.example", "10.0.0.0/8", "api.x.com:443"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(bypassed(&list, "localhost"));
        assert!(bypassed(&list, "db.internal"));
        assert!(bypassed(&list, "internal"));
        assert!(bypassed(&list, "a.corp.example"));
        assert!(bypassed(&list, "10.2.3.4"));
        assert!(bypassed(&list, "api.x.com"));
        assert!(!bypassed(&list, "example.com"));
        assert!(!bypassed(&list, "notinternal"));
        assert!(!bypassed(&list, "11.2.3.4"));
        assert!(bypassed(&["*".to_string()], "anything"));
    }
}
