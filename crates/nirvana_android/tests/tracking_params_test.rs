//! With ad blocking on, tracking query parameters (utm_*, fbclid, ...) come off a page's
//! address before it is requested and on every redirect, and the address bar shows the
//! clean URL. With ad blocking off, the address is left as typed.

use std::io::{Read, Write};
use std::sync::mpsc;

use nirvana_engine::engine::NirvanaEngine;

/// Serves `n` requests. `/go...` answers with a redirect that adds trackers; anything else
/// gets a small page. Reports each request line.
fn server(n: usize) -> (u16, mpsc::Receiver<String>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..n {
            let Ok((mut s, _)) = listener.accept() else { return };
            s.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(k) = s.read(&mut buf) {
                if k == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..k]);
                if data.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let line = String::from_utf8_lossy(&data).lines().next().unwrap_or("").to_string();
            let path = line.split(' ').nth(1).unwrap_or("").to_string();
            let resp = if path.starts_with("/go") {
                "HTTP/1.1 302 Found\r\nLocation: /land?fbclid=IwAR0abc&keep=1&utm_medium=social\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
            } else {
                let page = "<html><head><title>ok</title></head><body><p>ok</p></body></html>";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                    page.len()
                )
            };
            let _ = s.write_all(resp.as_bytes());
            let _ = tx.send(line);
        }
    });
    (port, rx)
}

fn next(rx: &mpsc::Receiver<String>) -> String {
    rx.recv_timeout(std::time::Duration::from_secs(10)).expect("server got a request")
}

#[test]
fn trackers_are_stripped_before_the_request() {
    let (port, rx) = server(1);
    let mut e = NirvanaEngine::new(400, 300);
    assert!(e.is_adblock_enabled());
    e.navigate(&format!("http://127.0.0.1:{port}/article?id=42&utm_source=news&utm_campaign=x&gclid=abc#top"))
        .expect("navigation");
    let line = next(&rx);
    assert!(line.starts_with("GET /article?id=42 "), "{line}");
    let shown = e.current_url().unwrap_or_default().to_string();
    assert!(shown.contains("/article?id=42"), "{shown}");
    assert!(!shown.contains("utm_") && !shown.contains("gclid"), "{shown}");
}

#[test]
fn trackers_added_by_a_redirect_are_stripped_too() {
    let (port, rx) = server(2);
    let mut e = NirvanaEngine::new(400, 300);
    e.navigate(&format!("http://127.0.0.1:{port}/go")).expect("navigation");
    assert!(next(&rx).starts_with("GET /go "));
    let landed = next(&rx);
    assert!(landed.starts_with("GET /land?keep=1 "), "{landed}");
}

#[test]
fn with_ad_blocking_off_the_address_is_left_alone() {
    let (port, rx) = server(1);
    let mut e = NirvanaEngine::new(400, 300);
    e.set_adblock_enabled(false);
    e.navigate(&format!("http://127.0.0.1:{port}/a?utm_source=news&id=1")).expect("navigation");
    assert!(next(&rx).starts_with("GET /a?utm_source=news&id=1 "));
}

#[test]
fn the_users_removeparam_rules_strip_their_parameters() {
    let (port, rx) = server(1);
    let mut e = NirvanaEngine::new(400, 300);
    e.add_adblock_rule("$removeparam=ref_src");
    e.navigate(&format!("http://127.0.0.1:{port}/p?ref_src=twsrc&q=rust")).expect("navigation");
    let line = next(&rx);
    assert!(line.starts_with("GET /p?q=rust "), "{line}");
}

#[test]
fn a_removeparam_rule_does_not_block_its_site() {
    // Before, the rule list parser read `||site^$removeparam=x` as a block rule for the
    // whole site, so adding such a rule broke every page there.
    let (port, rx) = server(1);
    let mut e = NirvanaEngine::new(400, 300);
    e.add_adblock_rule("||127.0.0.1^$removeparam=sid");
    e.navigate(&format!("http://127.0.0.1:{port}/x?sid=9&n=1")).expect("navigation");
    let line = next(&rx);
    assert!(line.starts_with("GET /x?n=1 "), "{line}");
}
