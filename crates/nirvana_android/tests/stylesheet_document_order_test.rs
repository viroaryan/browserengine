//! `<style>` and `<link rel=stylesheet>` sheets cascade in the order the page wrote them
//! (CSS Cascade 4 §6.5), not all linked sheets first.

use nirvana_engine::engine::NirvanaEngine;
use std::io::{Read, Write};
use std::net::TcpListener;

fn serve(pages: Vec<(&'static str, &'static str, &'static str)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
            let (status, ctype, body) = match pages.iter().find(|(p, _, _)| *p == path) {
                Some((_, c, b)) => ("200 OK", *c, *b),
                None => ("404 Not Found", "text/plain", "missing"),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    format!("http://{addr}")
}

fn colours(page: &'static str) -> String {
    let base = serve(vec![
        ("/", "text/html", page),
        ("/tokens.css", "text/css", ":root{--ink:#0f0f0f}.a{color:rgb(0, 0, 255)}"),
    ]);
    let mut e = NirvanaEngine::new(400, 700);
    e.navigate(&format!("{base}/")).expect("page loads");
    e.render();
    e.evaluate_js("var a=document.querySelector('.a'),b=document.querySelector('.b');getComputedStyle(a).color+' | '+getComputedStyle(b).backgroundColor")
        .expect("script runs")
}

#[test]
fn a_style_before_a_link_loses_to_it() {
    // YouTube's pattern: colour tokens reset in a <style>, set in a later <link>.
    let got = colours(
        "<!doctype html><style>:root{--ink:initial}.a{color:rgb(255, 0, 0)}</style><link rel=stylesheet href=/tokens.css><p class=a>a</p><div class=b style='background:var(--ink, red)'>b</div>",
    );
    assert_eq!(got, "rgb(0, 0, 255) | rgb(15, 15, 15)");
}

#[test]
fn a_style_after_a_link_wins_over_it() {
    let got = colours(
        "<!doctype html><link rel=stylesheet href=/tokens.css><style>.a{color:rgb(255, 0, 0)}:root{--ink:green}</style><p class=a>a</p><div class=b style='background:var(--ink, red)'>b</div>",
    );
    assert_eq!(got, "rgb(255, 0, 0) | rgb(0, 128, 0)");
}
