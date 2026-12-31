//! A web page must not hand its navigation to a local file. An HTTP redirect or a
//! `<meta http-equiv="refresh">` to `file:` used to be followed, so a site could load the
//! phone's files (the browser's own data included) as the page.

use std::io::{Read, Write};

use nirvana_engine::engine::NirvanaEngine;

/// Serves each request with the response `respond` builds from its path.
fn server(respond: fn(&str, u16) -> String) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().take(8) {
            let Ok(mut s) = stream else { continue };
            s.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
            let _ = s.write_all(respond(&path, port).as_bytes());
        }
    });
    port
}

fn html_response(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// A local file the attacker wants, with a marker that must never reach the page.
fn secret_file(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("nirvana-redirect-test-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("private.html");
    std::fs::write(&path, "<html><body><p id=secret>PRIVATE-MARKER</p></body></html>").unwrap();
    format!("file://{}", path.display())
}

fn page_text(e: &mut NirvanaEngine) -> String {
    e.render();
    e.evaluate_js("document.documentElement ? document.documentElement.outerHTML : ''").unwrap_or_default()
}

#[test]
fn an_http_redirect_to_a_file_is_not_followed() {
    let target = secret_file("http");
    // The target goes through a static so the plain fn that builds responses can read it.
    static TARGET: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TARGET.set(target).unwrap();
    let port = server(|_, _| {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            TARGET.get().unwrap()
        )
    });
    let mut e = NirvanaEngine::new(400, 300);
    let _ = e.navigate(&format!("http://127.0.0.1:{port}/go"));
    let text = page_text(&mut e);
    assert!(!text.contains("PRIVATE-MARKER"), "the redirect loaded the local file: {text}");
}

#[test]
fn a_meta_refresh_to_a_file_is_not_followed() {
    let target = secret_file("meta");
    static TARGET: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TARGET.set(target).unwrap();
    let port = server(|_, _| {
        html_response(&format!(
            r#"<html><head><meta http-equiv="refresh" content="0;url={}"></head><body>web page</body></html>"#,
            TARGET.get().unwrap()
        ))
    });
    let mut e = NirvanaEngine::new(400, 300);
    let _ = e.navigate(&format!("http://127.0.0.1:{port}/refresh"));
    let text = page_text(&mut e);
    assert!(!text.contains("PRIVATE-MARKER"), "the refresh loaded the local file: {text}");
    assert!(text.contains("web page"), "the web page itself still loads: {text}");
}

#[test]
fn web_redirects_still_work() {
    let port = server(|path, port| match path {
        "/start" => format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/landed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ),
        _ => html_response("<html><body><p id=ok>LANDED</p></body></html>"),
    });
    let mut e = NirvanaEngine::new(400, 300);
    e.navigate(&format!("http://127.0.0.1:{port}/start")).expect("redirect followed");
    assert!(page_text(&mut e).contains("LANDED"));
}
