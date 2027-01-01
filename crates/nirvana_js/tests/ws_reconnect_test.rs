//! A page that reconnects its WebSocket (chat, live scores, socket.io after a drop) keeps
//! working however often it reconnects: only sockets open at once count toward the
//! per-page limit. It used to count every socket ever opened, so the 17th reconnect
//! threw "WebSocket limit reached" and the page went quiet for good.

use nirvana_js::{JsRuntime, StorageBackend};
use nirvana_net::cookie::CookieJar;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Accepts every connection, completes the handshake and closes it at once (1000).
fn spawn_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for sock in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut sock = sock;
                let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&buf).into_owned();
                let Some(key) = head.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim().eq_ignore_ascii_case("sec-websocket-key").then(|| v.trim().to_string())
                }) else {
                    return;
                };
                let accept = nirvana_net::ws::accept_key(&key);
                let _ = sock.write_all(
                    format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n")
                        .as_bytes(),
                );
                let _ = sock.write_all(&[0x88, 0x02, 0x03, 0xE8]);
                let _ = sock.flush();
                std::thread::sleep(Duration::from_millis(50));
                let _ = sock.read(&mut chunk);
            });
        }
    });
    port
}

#[test]
fn reconnecting_many_times_keeps_working() {
    let port = spawn_server();
    let mut rt = JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        "http://127.0.0.1",
        Rc::new(RefCell::new(CookieJar::new())),
        &format!("http://127.0.0.1:{port}/page"),
    );
    rt.eval(&format!(
        r#"
        globalThis.opens = 0; globalThis.failure = '';
        function connect() {{
          var ws;
          try {{ ws = new WebSocket("ws://127.0.0.1:{port}/live"); }} catch (e) {{ failure = String(e); return; }}
          ws.onopen = function () {{ opens++; }};
          ws.onclose = function () {{ if (opens < 24) connect(); }};
        }}
        connect();
        "#
    ))
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        let _ = rt.pump_network();
        let _ = rt.step_timers(16);
        let done = rt.eval("String(opens >= 24 || failure !== '')").unwrap_or_default();
        if done == "true" {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rt.eval("failure").unwrap(), "");
    assert_eq!(rt.eval("String(opens)").unwrap(), "24");
}

#[test]
fn sockets_open_at_once_are_still_capped() {
    let port = spawn_server();
    let mut rt = JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        "http://127.0.0.1",
        Rc::new(RefCell::new(CookieJar::new())),
        &format!("http://127.0.0.1:{port}/page"),
    );
    // Twenty at once: the ones past the limit fail (an `error` event) without opening.
    rt.eval(&format!(
        r#"globalThis.refused = 0;
        for (var i = 0; i < 20; i++) {{ var w = new WebSocket("ws://127.0.0.1:{port}/x" + i); w.onerror = function () {{ refused++; }}; }}"#
    ))
    .unwrap();
    for _ in 0..20 {
        let _ = rt.pump_network();
        let _ = rt.step_timers(16);
    }
    let cap = nirvana_js::ws::MAX_WS_PER_PAGE;
    assert_eq!(rt.eval("String(refused)").unwrap(), (20 - cap).to_string());
}
