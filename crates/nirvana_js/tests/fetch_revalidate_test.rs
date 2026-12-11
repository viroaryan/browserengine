//! A stale cached `fetch()` response is revalidated with its validator: an unchanged file
//! comes back as a 304 and the page still gets the full stored body.
use std::cell::RefCell;
use std::io::{Read, Write};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nirvana_html::parse_html;
use nirvana_js::runtime::JsRuntime;
use nirvana_net::cache::ResourceCache;

/// Serves `answers` in order, one per connection, and records each request's head.
fn scripted_server(answers: Vec<String>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for answer in answers {
            let Ok((mut s, _)) = listener.accept() else { return };
            let mut buf = vec![0u8; 8192];
            let n = s.read(&mut buf).unwrap_or(0);
            log.lock().unwrap().push(String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase());
            let _ = s.write_all(answer.as_bytes());
        }
    });
    (port, seen)
}

fn ok(body: &str, extra: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn not_modified() -> String {
    "HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nCache-Control: max-age=0\r\nConnection: close\r\n\r\n".to_string()
}

fn runtime(port: u16) -> (JsRuntime, Arc<ResourceCache>) {
    let mut rt = JsRuntime::new();
    rt.set_url(&format!("http://127.0.0.1:{port}/"));
    rt.bind_dom(Rc::new(RefCell::new(parse_html("<html><body></body></html>")))).unwrap();
    let cache = Arc::new(ResourceCache::default());
    rt.set_resource_cache(cache.clone());
    (rt, cache)
}

fn fetch_text(rt: &mut JsRuntime, url: &str, init: &str) -> String {
    rt.eval(&format!(
        "globalThis.got = 'pending'; fetch('{url}'{init}).then(function (r) {{ return r.text().then(function (t) {{ got = r.status + ':' + t; }}); }}).catch(function (e) {{ got = 'err ' + e; }});"
    ))
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while rt.pending_network() > 0 && Instant::now() < deadline {
        rt.pump_network();
        std::thread::sleep(Duration::from_millis(5));
    }
    rt.pump_network();
    rt.flush_microtasks();
    rt.eval("got").unwrap()
}

#[test]
fn an_unchanged_file_is_revalidated_not_downloaded_again() {
    let (port, seen) = scripted_server(vec![
        ok("first body", "ETag: \"v1\"\r\nCache-Control: max-age=0\r\n"),
        not_modified(),
    ]);
    let (mut rt, _cache) = runtime(port);
    let url = format!("http://127.0.0.1:{port}/data.txt");
    assert_eq!(fetch_text(&mut rt, &url, ""), "200:first body");
    assert_eq!(fetch_text(&mut rt, &url, ""), "200:first body");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(!seen[0].contains("if-none-match"));
    assert!(seen[1].contains("if-none-match: \"v1\""), "{}", seen[1]);
}

#[test]
fn a_changed_file_replaces_the_stored_copy() {
    let (port, seen) = scripted_server(vec![
        ok("old", "ETag: \"v1\"\r\nCache-Control: max-age=0\r\n"),
        ok("new", "ETag: \"v2\"\r\nCache-Control: max-age=0\r\n"),
        not_modified_v2(),
    ]);
    let (mut rt, _cache) = runtime(port);
    let url = format!("http://127.0.0.1:{port}/data.txt");
    assert_eq!(fetch_text(&mut rt, &url, ""), "200:old");
    assert_eq!(fetch_text(&mut rt, &url, ""), "200:new");
    assert_eq!(fetch_text(&mut rt, &url, ""), "200:new");
    let seen = seen.lock().unwrap();
    assert!(seen[1].contains("if-none-match: \"v1\""));
    assert!(seen[2].contains("if-none-match: \"v2\""));
}

fn not_modified_v2() -> String {
    "HTTP/1.1 304 Not Modified\r\nETag: \"v2\"\r\nConnection: close\r\n\r\n".to_string()
}

#[test]
fn a_fresh_copy_needs_no_request_and_page_validators_reach_the_page() {
    let (port, seen) = scripted_server(vec![
        ok("cached", "ETag: \"v1\"\r\nCache-Control: max-age=600\r\n"),
        ok("other", "ETag: \"o1\"\r\nCache-Control: max-age=0\r\n"),
        not_modified(),
    ]);
    let (mut rt, _cache) = runtime(port);
    let url = format!("http://127.0.0.1:{port}/a.txt");
    assert_eq!(fetch_text(&mut rt, &url, ""), "200:cached");
    assert_eq!(fetch_text(&mut rt, &url, ""), "200:cached");
    assert_eq!(seen.lock().unwrap().len(), 1, "a fresh copy must not hit the network");

    // When the page sends its own If-None-Match, the server's 304 is the page's answer.
    let other = format!("http://127.0.0.1:{port}/b.txt");
    assert_eq!(fetch_text(&mut rt, &other, ""), "200:other");
    let got = fetch_text(&mut rt, &other, ", { headers: { 'If-None-Match': '\"o1\"' } }");
    assert!(got.starts_with("304:"), "{got}");
}
