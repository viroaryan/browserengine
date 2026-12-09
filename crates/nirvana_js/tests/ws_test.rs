//! The page-facing `WebSocket` class, driven end-to-end: open → message → close against
//! a loopback server, plus the mixed-content refusal path.

use nirvana_js::{JsRuntime, StorageBackend};
use nirvana_net::cookie::CookieJar;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Minimal RFC 6455 echo server (same shape as the nirvana_net test's server).
fn spawn_echo_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::Builder::new()
        .name("ws-js-test-server".into())
        .spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = match sock.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&chunk[..n]);
            }
            let head = String::from_utf8_lossy(&buf).into_owned();
            let Some(key) = head.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("sec-websocket-key")
                    .then(|| v.trim().to_string())
            }) else {
                return;
            };
            let accept = nirvana_net::ws::accept_key(&key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                 Connection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            let _ = sock.write_all(resp.as_bytes());
            let mut hdr = [0u8; 2];
            if sock.read_exact(&mut hdr).is_err() {
                return;
            }
            let len = (hdr[1] & 0x7F) as usize;
            let mut mask = [0u8; 4];
            if sock.read_exact(&mut mask).is_err() {
                return;
            }
            let mut payload = vec![0u8; len];
            if sock.read_exact(&mut payload).is_err() {
                return;
            }
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            let mut reply = vec![0x81, len as u8];
            reply.extend_from_slice(&payload);
            let _ = sock.write_all(&reply);
            let _ = sock.write_all(&[0x88, 0x02, 0x03, 0xE8]);
            let _ = sock.flush();
            std::thread::sleep(Duration::from_millis(50));
            let _ = sock.read(&mut chunk);
        })
        .unwrap();
    port
}

fn runtime_at(origin: &str, url: &str) -> JsRuntime {
    JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        origin,
        Rc::new(RefCell::new(CookieJar::new())),
        url,
    )
}

/// Pumps sockets and timers until the script's event log contains `needle`, or times out.
fn pump_until(runtime: &mut JsRuntime, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut state = String::new();
    while Instant::now() < deadline {
        let _ = runtime.pump_network();
        let _ = runtime.step_timers(16);
        state = runtime.eval("globalThis.__events.join('|')").unwrap_or_default();
        if state.contains(needle) {
            return state;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    state
}

#[test]
fn page_sees_open_message_and_clean_close() {
    let port = spawn_echo_server();
    let mut runtime = runtime_at(
        "http://127.0.0.1",
        &format!("http://127.0.0.1:{port}/page"),
    );
    runtime
        .eval(&format!(
            r#"
            globalThis.__events = [];
            var ws = new WebSocket("ws://127.0.0.1:{port}/echo");
            ws.onopen = function () {{ globalThis.__events.push("open"); ws.send("hi from page"); }};
            ws.onmessage = function (e) {{ globalThis.__events.push("msg:" + e.data); }};
            ws.onclose = function (e) {{ globalThis.__events.push("close:" + e.code + ":" + (e.wasClean ? 1 : 0)); }};
        "#
        ))
        .expect("the script must run");

    let state = pump_until(&mut runtime, "close:");
    assert!(state.contains("open"), "no open event: {state}");
    assert!(state.contains("msg:hi from page"), "no echo message: {state}");
    assert!(state.contains("close:1000:1"), "no clean close: {state}");
    assert_eq!(
        runtime.eval("ws.readyState").unwrap_or_default(),
        "3",
        "the socket must end CLOSED"
    );
}

#[test]
fn mixed_content_ws_is_refused_asynchronously() {
    let port = spawn_echo_server(); // never reached; the policy must refuse first
    let mut runtime = runtime_at("https://secure.example", "https://secure.example/page");
    runtime
        .eval(&format!(
            r#"
            globalThis.__events = [];
            var ws = new WebSocket("ws://127.0.0.1:{port}/nope");
            ws.onerror = function () {{ globalThis.__events.push("error"); }};
            ws.onclose = function (e) {{ globalThis.__events.push("close:" + e.code); }};
            ws.onopen = function () {{ globalThis.__events.push("open"); }};
        "#
        ))
        .expect("the script must run");

    let state = pump_until(&mut runtime, "close:");
    assert!(!state.contains("open"), "a mixed-content socket must never open: {state}");
    assert!(state.contains("error"), "an error event is required: {state}");
    assert!(state.contains("close:1006"), "the refusal surfaces as close 1006: {state}");
    assert_eq!(
        runtime.eval("ws.readyState").unwrap_or_default(),
        "3",
        "the socket must end CLOSED"
    );
}

#[test]
fn relative_and_foreign_schemes_throw_syntax_error() {
    let mut runtime = runtime_at("http://a.example", "http://a.example/page");
    let threw = runtime
        .eval(
            "var ok = false; try { new WebSocket('/relative'); } catch (e) { ok = e instanceof SyntaxError; } String(ok)",
        )
        .unwrap_or_default();
    assert_eq!(threw, "true", "a relative URL must throw a SyntaxError");

    let threw = runtime
        .eval(
            "var ok = false; try { new WebSocket('http://a.example/x'); } catch (e) { ok = e instanceof SyntaxError; } String(ok)",
        )
        .unwrap_or_default();
    assert_eq!(threw, "true", "a non-ws scheme must throw a SyntaxError");
}

/// The unused-socket warning silencer: the server in the refusal test is never reached.
#[allow(dead_code)]
fn _tcp_type_witness(_: TcpStream) {}
