//! A page built from many ES module chunks, as GitHub's and other large apps are, loads
//! them all: the module loader's old cap of 96 modules per page made every later
//! `import()` fail, which left GitHub's Issues page empty.

use nirvana_engine::engine::NirvanaEngine;
use std::io::{Read, Write};
use std::net::TcpListener;

const CHUNKS: usize = 300;

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
            let (ct, body) = if path == "/" {
                ("text/html", r#"<!doctype html><body><p id="out">loading</p><script type="module" src="/app.js"></script></body>"#.to_string())
            } else if path == "/app.js" {
                ("text/javascript", format!(
                    "const all = []; for (let i = 0; i < {CHUNKS}; i++) all.push(import('./chunks/c' + i + '.js'));\n\
                     Promise.all(all).then(ms => {{ document.getElementById('out').textContent = 'sum ' + ms.reduce((a, m) => a + m.n, 0); }},\n\
                     e => {{ document.getElementById('out').textContent = 'failed ' + e; }});"
                ))
            } else if let Some(i) = path.strip_prefix("/chunks/c").and_then(|s| s.strip_suffix(".js")) {
                ("text/javascript", format!("export const n = {i};"))
            } else {
                let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                continue;
            };
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
        }
    });
    format!("http://{addr}/")
}

#[test]
fn hundreds_of_module_chunks_all_load() {
    let mut e = NirvanaEngine::new(400, 800);
    e.navigate(&serve()).unwrap();
    for _ in 0..100 {
        e.step_timers(20);
        if e.evaluate_js("document.getElementById('out').textContent").unwrap() != "loading" {
            break;
        }
    }
    let want = (0..CHUNKS).sum::<usize>();
    assert_eq!(e.evaluate_js("document.getElementById('out').textContent").unwrap(), format!("sum {want}"));
}
