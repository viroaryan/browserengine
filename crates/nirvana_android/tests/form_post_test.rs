//! `method=post` forms send their fields in the request body. Before, a tapped POST form
//! was sent as a GET with the fields (passwords included) in the URL, and a script
//! `form.submit()` with `method=post` was dropped.

use std::io::{Read, Write};
use std::sync::mpsc;

use nirvana_engine::engine::NirvanaEngine;
use nirvana_engine::interaction::{FormSubmission, encode_form_body};

/// Serves one request and reports it as (request line, headers + body text).
fn one_request_server() -> (u16, mpsc::Receiver<(String, String)>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            s.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            // Read until the headers end and Content-Length bytes of body arrived.
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&data).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                        .unwrap_or(0);
                    if data.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&data).to_string();
            let line = text.lines().next().unwrap_or("").to_string();
            let page = "<html><body><p id=done>thanks</p></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                page.len()
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = tx.send((line, text));
        }
    });
    (port, rx)
}

#[test]
fn script_submit_of_a_post_form_sends_a_post_body() {
    let (port, rx) = one_request_server();
    let mut e = NirvanaEngine::new(400, 300);
    let html = format!(
        r#"<html><body><form id=f method=post action="http://127.0.0.1:{port}/login">
             <input name=user value="aryan"><input name=pass type=password value="s3 cr&t"></form></body></html>"#
    );
    e.load_html(&html, Some("http://127.0.0.1/"));
    e.render();
    e.evaluate_js("document.getElementById('f').submit()").unwrap();
    let url = e.take_script_navigation().expect("submit navigates");
    assert_eq!(url, format!("http://127.0.0.1:{port}/login"), "no fields in the URL");
    e.navigate(&url).expect("post navigation");
    let (line, raw) = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("server got a request");
    assert!(line.starts_with("POST /login "), "{line}");
    assert!(raw.to_ascii_lowercase().contains("content-type: application/x-www-form-urlencoded"), "{raw}");
    assert!(raw.ends_with("user=aryan&pass=s3+cr%26t"), "{raw}");
    let done = e.evaluate_js("document.getElementById('done') ? 'yes' : 'no'").unwrap();
    assert!(done.contains("yes"), "the response page loaded: {done}");
}

#[test]
fn a_later_visit_to_the_same_url_is_a_plain_get() {
    let (port, rx) = one_request_server();
    let mut e = NirvanaEngine::new(400, 300);
    let html = format!(r#"<html><body><form id=f method=post action="http://127.0.0.1:{port}/p"><input name=a value=1></form></body></html>"#);
    e.load_html(&html, Some("http://127.0.0.1/"));
    e.render();
    e.evaluate_js("document.getElementById('f').submit()").unwrap();
    let url = e.take_script_navigation().unwrap();
    // The app opened some other page instead; the stored body must not leak into it.
    let _ = e.create_nav_snapshot("http://127.0.0.1:1/elsewhere");
    let snap = e.create_nav_snapshot(&url);
    assert!(snap.post.is_some(), "the submitted body waits for its URL");
    let again = e.create_nav_snapshot(&url);
    assert!(again.post.is_none(), "the body is used once");
    drop(rx);
}

#[test]
fn encodings_follow_enctype() {
    let pairs = vec![("a b".to_string(), "x&y".to_string()), ("n".to_string(), "line1\nline2".to_string())];
    let (ct, body) = encode_form_body("", &pairs, 1);
    assert_eq!(ct, "application/x-www-form-urlencoded");
    assert_eq!(String::from_utf8(body).unwrap(), "a+b=x%26y&n=line1%0Aline2");
    let (ct, body) = encode_form_body("text/plain", &pairs, 1);
    assert_eq!(ct, "text/plain");
    assert_eq!(String::from_utf8(body).unwrap(), "a b=x&y\r\nn=line1\nline2\r\n");
    let (ct, body) = encode_form_body("multipart/form-data", &pairs, 0xabc);
    let boundary = ct.strip_prefix("multipart/form-data; boundary=").expect("boundary");
    let text = String::from_utf8(body).unwrap();
    assert!(text.starts_with(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"a b\"\r\n\r\nx&y\r\n")), "{text}");
    assert!(text.contains("line1\r\nline2"), "newlines become CRLF: {text}");
    assert!(text.ends_with(&format!("--{boundary}--\r\n")));
    // The enum is part of the public API the app's tap path uses.
    let _ = FormSubmission::Get(String::new());
}

#[test]
fn a_tapped_post_form_builds_a_body_not_a_query() {
    use nirvana_engine::interaction::build_form_submission;
    let dom = nirvana_html::parse_html(
        r#"<form id=f method=post action="/login"><input name=user value=u><input name=pass type=password value=p>
             <button id=b>Go</button><button id=g formmethod=get formaction="/search">Find</button></form>"#,
    );
    let find = |id: &str| dom.nodes().find(|&n| dom.get_attribute(n, "id") == Some(id)).unwrap();
    let (f, b, g) = (find("f"), find("b"), find("g"));
    let buffers = std::collections::HashMap::new();
    match build_form_submission(&dom, f, Some(b), &buffers, Some("https://site.example/page?x=1")) {
        Some(FormSubmission::Post { url, content_type, body }) => {
            assert_eq!(url, "https://site.example/login");
            assert_eq!(content_type, "application/x-www-form-urlencoded");
            assert_eq!(String::from_utf8(body).unwrap(), "user=u&pass=p");
        }
        other => panic!("expected a POST, got {other:?}"),
    }
    match build_form_submission(&dom, f, Some(g), &buffers, Some("https://site.example/page")) {
        Some(FormSubmission::Get(url)) => assert_eq!(url, "https://site.example/search?user=u&pass=p"),
        other => panic!("formmethod=get should win, got {other:?}"),
    }
}
