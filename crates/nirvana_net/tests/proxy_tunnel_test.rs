//! The engine's connections go through the network's proxy with `CONNECT`, as browsers
//! do on networks that reach the web only through one; the site is named to the proxy,
//! which resolves it, and the proxy's refusal comes back as a connect error. (Its own
//! process: the proxy setting is process-wide.)

use nirvana_net::client::{Client, ClientError, IpFamily, Options};
use nirvana_net::proxy::{set_proxy, ProxyConfig};
use nirvana_url::Url;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

fn read_head(s: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if s.read(&mut b).unwrap_or(0) == 0 {
            break;
        }
        buf.push(b[0]);
    }
    String::from_utf8_lossy(&buf).to_string()
}

/// A proxy that records each CONNECT head and tunnels `site.test:80` to `origin_port`;
/// anything else gets 403.
fn proxy(origin_port: u16) -> (u16, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let seen = s2.clone();
            std::thread::spawn(move || {
                let mut c = c;
                let head = read_head(&mut c);
                seen.lock().unwrap().push(head.clone());
                if !head.starts_with("CONNECT site.test:80 HTTP/1.1\r\n") {
                    let _ = c.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
                    return;
                }
                let up = TcpStream::connect(("127.0.0.1", origin_port)).unwrap();
                c.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").unwrap();
                let (mut a, mut b) = (c.try_clone().unwrap(), up.try_clone().unwrap());
                let (mut c2, mut up2) = (c, up);
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut a, &mut up2);
                });
                let _ = std::io::copy(&mut b, &mut c2);
            });
        }
    });
    (port, seen)
}

fn origin() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let mut c = c;
            let head = read_head(&mut c);
            if let Some(key) = head.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")) {
                let accept = nirvana_net::ws::accept_key(key.trim());
                let _ = c.write_all(format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").as_bytes());
                let _ = c.write_all(&[0x81, 0x02, b'h', b'i']);
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            let host = head.lines().find_map(|l| l.strip_prefix("Host: ")).unwrap_or("").to_string();
            let body = format!("hello via tunnel, host={host}");
            let _ = c.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
        }
    });
    port
}

#[test]
fn requests_tunnel_through_the_proxy_and_refusals_are_errors() {
    let (pport, seen) = proxy(origin());
    set_proxy(Some(ProxyConfig {
        host: "127.0.0.1".into(),
        port: pport,
        authorization: Some("Basic dTpw".into()),
        bypass: vec!["direct.test".into()],
    }));
    let client = Client::default();
    // `site.test` does not resolve here: only the proxy knows it.
    let r = client.send("GET", &Url::parse("http://site.test/page").unwrap(), &[], None, &opts()).unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(String::from_utf8_lossy(&r.body), "hello via tunnel, host=site.test");
    let heads = seen.lock().unwrap().clone();
    assert_eq!(heads.len(), 1);
    assert!(heads[0].contains("Host: site.test:80\r\n") && heads[0].contains("Proxy-Authorization: Basic dTpw\r\n"), "{}", heads[0]);

    // A WebSocket goes through the same tunnel (chat and live pages on a proxied network).
    let ws = nirvana_net::ws::parse_ws_url("ws://site.test/live").unwrap();
    let (mut wsc, _) = nirvana_net::ws::WsClient::connect(&ws, &[], &[], Duration::from_secs(2), Duration::from_secs(3)).unwrap();
    let msg = wsc.read_message(1 << 16);
    assert!(format!("{msg:?}").contains("hi"), "{msg:?}");
    assert_eq!(seen.lock().unwrap().len(), 2);
    seen.lock().unwrap().truncate(1);

    // The proxy says no: a connect error, the page's "can't reach" path.
    let err = client.send("GET", &Url::parse("http://other.test/").unwrap(), &[], None, &opts()).unwrap_err();
    assert!(matches!(&err, ClientError::Connect(m) if m.contains("403")), "{err:?}");

    // A bypassed host goes direct (and so fails to resolve here), without the proxy.
    let before = seen.lock().unwrap().len();
    let err = client.send("GET", &Url::parse("http://direct.test/").unwrap(), &[], None, &opts()).unwrap_err();
    assert!(matches!(err, ClientError::Resolve(_) | ClientError::Connect(_)));
    assert_eq!(seen.lock().unwrap().len(), before);

    // Told there is no proxy, connections go direct.
    set_proxy(None);
    assert!(client.send("GET", &Url::parse("http://site.test/").unwrap(), &[], None, &opts()).is_err());
    assert_eq!(seen.lock().unwrap().len(), before);
}
