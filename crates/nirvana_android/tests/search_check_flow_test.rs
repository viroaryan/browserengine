//! A search engine's "are you a browser" check, as Google runs one: the first page sets a
//! cookie from script and moves on with `location.replace`; the next request must carry
//! that cookie; and the note the check keeps hidden must not count as the page's text
//! (the app reads that text to decide whether it got results).

use nirvana_engine::engine::NirvanaEngine;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

const CHECK: &str = r#"<!DOCTYPE html><html><head><title>Google Search</title></head><body>
<noscript><meta content="0;url=/enablejs" http-equiv="refresh"><div>Please click here if you are not redirected within a few seconds.</div></noscript>
<div id="trouble" style="display:none">If you're having trouble accessing Google Search, please click here.</div>
<div hidden>Send feedback</div>
<script>
  setTimeout(function () {
    document.cookie = 'SG_SS=token123; path=/';
    location.replace('/search?q=hello&sei=abc');
  }, 60);
  setTimeout(function () { document.getElementById('trouble').setAttribute('style', ''); }, 2000);
</script></body></html>"#;

const RESULTS: &str = "<!DOCTYPE html><html><head><title>hello - Google Search</title></head><body>\
<div id=\"search\"><h3>Hello - Wikipedia</h3><p>Hello is a salutation or greeting in the English language.</p></div></body></html>";

fn serve() -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = if req.starts_with("GET /search?q=hello&sei=abc") { RESULTS } else { CHECK };
            log.lock().unwrap().push(req);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (port, seen)
}

#[test]
fn hidden_text_is_not_read_as_the_page_text() {
    let mut e = NirvanaEngine::new(400, 800);
    e.load_html(CHECK, None);
    let text = e.page_text_snippet(512);
    assert!(!text.contains("trouble"), "hidden note read as page text: {text:?}");
    assert!(!text.contains("feedback"), "[hidden] text read as page text: {text:?}");
    assert!(!text.contains("redirected"), "noscript text read as page text: {text:?}");
}

#[test]
fn a_search_check_moves_on_to_results_with_its_cookie() {
    let (port, seen) = serve();
    let mut e = NirvanaEngine::new(400, 800);
    e.navigate(&format!("http://127.0.0.1:{port}/search?q=hello")).expect("loopback navigation");
    let mut next = None;
    for _ in 0..50 {
        e.step_timers(40);
        if let Some(url) = e.take_script_navigation() {
            next = Some(url);
            break;
        }
    }
    let next = next.expect("the check's script moved on");
    assert!(next.ends_with("/search?q=hello&sei=abc"), "{next}");
    e.navigate(&next).expect("results load");
    let reqs = seen.lock().unwrap().clone();
    let second = reqs.iter().find(|r| r.starts_with("GET /search?q=hello&sei=abc")).expect("second request");
    assert!(
        second.lines().any(|l| l.to_ascii_lowercase().starts_with("cookie:") && l.contains("SG_SS=token123")),
        "the check's cookie went with the next request: {second}"
    );
    assert!(e.page_text_snippet(512).contains("Hello is a salutation"));
}
