//! A page used for a long time keeps its network: YouTube's endless feed, a chat or a
//! dashboard that polls make hundreds of requests. The old cap of 400 requests for a
//! page's whole life made every later `fetch` fail with "request limit reached"; now only
//! a burst of over 1200 in one minute is refused.

use nirvana_engine::engine::NirvanaEngine;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::time::{Duration, Instant};

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (ct, body) = if path == "/" {
                    ("text/html", r#"<!doctype html><p id="out">0</p><script>
                      var ok = 0, failed = 0, n = 0;
                      function next() {
                        if (n >= 450) return;
                        var i = n++;
                        fetch('/feed?page=' + i).then(function (r) { return r.text(); })
                          .then(function () { ok++; document.getElementById('out').textContent = ok + ' ' + failed; next(); },
                                function () { failed++; document.getElementById('out').textContent = ok + ' ' + failed; next(); });
                      }
                      for (var k = 0; k < 6; k++) next();
                    </script>"#.to_string())
                } else {
                    ("application/json", "{\"items\":[]}".to_string())
                };
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            });
        }
    });
    format!("http://{addr}/")
}

#[test]
fn hundreds_of_requests_over_a_session_all_go_through() {
    let mut e = NirvanaEngine::new(400, 800);
    e.navigate(&serve()).unwrap();
    let start = Instant::now();
    let mut last = String::new();
    while start.elapsed() < Duration::from_secs(30) {
        e.step_timers(10);
        last = e.evaluate_js("document.getElementById('out').textContent").unwrap();
        if last == "450 0" || last.ends_with(" 1") {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(last, "450 0", "every request succeeds");
}

#[test]
fn only_a_burst_in_one_minute_is_refused() {
    let jar = Rc::new(RefCell::new(nirvana_net::cookie::CookieJar::new()));
    let bridge = nirvana_js::net::NetBridge::new(jar, Rc::new(RefCell::new("https://example.com/".into())));
    let t0 = Instant::now();
    for _ in 0..nirvana_js::net::MAX_REQUESTS_PER_MINUTE {
        assert!(bridge.may_start_request(t0));
        bridge.note_request_started(t0);
    }
    assert!(!bridge.may_start_request(t0 + Duration::from_secs(30)), "a tight loop is stopped");
    assert!(bridge.may_start_request(t0 + Duration::from_secs(61)), "a minute later the page may go on");
}
