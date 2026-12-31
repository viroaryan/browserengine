//! `EventSource` against a loopback server. It used to be a stub that never connected
//! (readyState 2 from the start, listeners ignored).

use nirvana_js::{JsRuntime, StorageBackend};
use nirvana_net::cookie::CookieJar;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Serves `/events` (a chunked stream that ends after a few events, then on the next
/// connection one more event and stays open), `/plain` (wrong content type), and
/// `/open-cors` (an event stream that allows any origin). Records each request head.
fn spawn_server() -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        let mut events_conns = 0;
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { continue };
            s.set_read_timeout(Some(Duration::from_secs(5))).ok();
            let mut data = Vec::new();
            let mut buf = [0u8; 2048];
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                if data.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let head = String::from_utf8_lossy(&data).to_string();
            log.lock().unwrap().push(head.clone());
            let path = head.split(' ').nth(1).unwrap_or("").to_string();
            let chunk = |s: &mut std::net::TcpStream, body: &str| {
                let _ = s.write_all(format!("{:x}\r\n{body}\r\n", body.len()).as_bytes());
                let _ = s.flush();
            };
            match path.as_str() {
                "/events" => {
                    events_conns += 1;
                    let _ = s.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\r\n",
                    );
                    if events_conns == 1 {
                        chunk(&mut s, ": hello comment\nretry: 300\n\nid: 7\ndata: hello\ndata: wor");
                        std::thread::sleep(Duration::from_millis(30));
                        chunk(&mut s, "ld\n\nevent: score\ndata: 3-1\n\n");
                        let _ = s.write_all(b"0\r\n\r\n");
                        let _ = s.flush();
                    } else {
                        chunk(&mut s, "data: again\n\n");
                        std::thread::sleep(Duration::from_secs(3));
                    }
                }
                "/plain" => {
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\nhi");
                }
                "/open-cors" => {
                    let _ = s.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 13\r\n\r\ndata: cross\n\n",
                    );
                }
                _ => {
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 13\r\n\r\ndata: nocors\n\n");
                }
            }
        }
    });
    (port, seen)
}

fn runtime_at(url: &str) -> JsRuntime {
    JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        "http://127.0.0.1",
        Rc::new(RefCell::new(CookieJar::new())),
        url,
    )
}

fn pump_until(rt: &mut JsRuntime, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut state = String::new();
    while Instant::now() < deadline {
        let _ = rt.pump_network();
        let _ = rt.step_timers(16);
        state = rt.eval("globalThis.__log.join('|')").unwrap_or_default();
        if state.contains(needle) {
            return state;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    state
}

#[test]
fn messages_named_events_and_reconnect_with_last_event_id() {
    let (port, seen) = spawn_server();
    let mut rt = runtime_at(&format!("http://127.0.0.1:{port}/page"));
    rt.eval(
        r#"
        globalThis.__log = [];
        var es = new EventSource('/events');
        __log.push('state:' + es.readyState);
        es.onopen = function () { __log.push('open'); };
        es.onmessage = function (e) { __log.push('msg:' + e.data + ':' + e.lastEventId + ':' + e.origin); };
        es.addEventListener('score', function (e) { __log.push('score:' + e.data); });
        es.onerror = function () { __log.push('error:' + es.readyState); };
    "#,
    )
    .expect("script runs");
    let state = pump_until(&mut rt, "msg:again");
    assert!(state.starts_with("state:0|open"), "{state}");
    let origin = format!("http://127.0.0.1:{port}");
    assert!(state.contains(&format!("msg:hello\nworld:7:{origin}")), "data lines join with a newline: {state}");
    assert!(state.contains("score:3-1"), "{state}");
    assert!(state.contains(&format!("error:0|open|msg:again:7:{origin}")), "dropped, reconnected: {state}");
    let heads = seen.lock().unwrap().clone();
    let events: Vec<&String> = heads.iter().filter(|h| h.starts_with("GET /events ")).collect();
    assert_eq!(events.len(), 2, "{heads:?}");
    let second = events[1].to_ascii_lowercase();
    assert!(second.contains("last-event-id: 7"), "{second}");
    assert!(second.contains("accept: text/event-stream"), "{second}");
    assert_eq!(rt.eval("es.url").unwrap().trim_matches('"'), format!("http://127.0.0.1:{port}/events"));
    rt.eval("es.close()").unwrap();
    assert_eq!(rt.eval("es.readyState").unwrap(), "2");
}

#[test]
fn a_wrong_content_type_closes_the_source_for_good() {
    let (port, seen) = spawn_server();
    let mut rt = runtime_at(&format!("http://127.0.0.1:{port}/page"));
    rt.eval(
        "globalThis.__log = []; var es = new EventSource('/plain');
         es.onopen = function () { __log.push('open'); };
         es.onerror = function () { __log.push('error:' + es.readyState); };",
    )
    .unwrap();
    let state = pump_until(&mut rt, "error:");
    assert_eq!(state, "error:2");
    std::thread::sleep(Duration::from_millis(600));
    let _ = rt.pump_network();
    let plain = seen.lock().unwrap().iter().filter(|h| h.starts_with("GET /plain ")).count();
    assert_eq!(plain, 1, "no reconnect after a fatal answer");
}

#[test]
fn cross_origin_streams_need_cors() {
    let (port, _) = spawn_server();
    // The page is on 127.0.0.1; `localhost` is another origin.
    let mut rt = runtime_at(&format!("http://127.0.0.1:{port}/page"));
    rt.eval(&format!(
        "globalThis.__log = [];
         var no = new EventSource('http://localhost:{port}/no-cors');
         no.onmessage = function (e) {{ __log.push('leak:' + e.data); }};
         no.onerror = function () {{ __log.push('no-cors:' + no.readyState); }};
         var yes = new EventSource('http://localhost:{port}/open-cors');
         yes.onmessage = function (e) {{ __log.push('ok:' + e.data); yes.close(); }};"
    ))
    .unwrap();
    let state = pump_until(&mut rt, "ok:cross");
    let state = if state.contains("no-cors") { state } else { pump_until(&mut rt, "no-cors") };
    assert!(state.contains("no-cors:2"), "{state}");
    assert!(state.contains("ok:cross"), "{state}");
    assert!(!state.contains("leak"), "{state}");
}

#[test]
fn bad_urls_throw_a_syntax_error() {
    let mut rt = runtime_at("http://127.0.0.1/page");
    let out = rt.eval("try { new EventSource('ftp://x/'); 'no' } catch (e) { e.name }").unwrap();
    assert_eq!(out.trim_matches('"'), "SyntaxError");
}
