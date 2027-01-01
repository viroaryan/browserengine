//! Images report their real state to script: `complete` is false while loading,
//! `naturalWidth` is 0 until loaded, a failed image gets `error`, `decode()` waits for the
//! load (or rejects), and `new Image()` preloads really load. Before, `complete` was always
//! true, `naturalWidth` read the width attribute, `decode()` resolved at once, failed
//! images never fired `error`, and `new Image()` fired `onload` after a timer without
//! loading anything.

use nirvana_engine::engine::{fetch_navigation_offline_safe, NirvanaEngine};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

fn serve(pages: Vec<(&'static str, &'static str, Vec<u8>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
            let found = pages.iter().find(|(p, _, _)| *p == path).map(|(_, c, b)| (*c, b.clone()));
            let (status, ctype, body) = match found {
                Some((c, b)) => ("200 OK", c, b),
                None => ("404 Not Found", "text/plain", b"missing".to_vec()),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&body);
        }
    });
    format!("http://{addr}")
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([0, 255, 0]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

const PAGE: &str = r#"<!doctype html><body style="margin:0">
<img id=ok src="/a.png" width=50><img id=bad src="/missing.png">
<script>
  var log = [];
  var ok = document.getElementById('ok'), bad = document.getElementById('bad');
  log.push('start:' + ok.complete + ',' + ok.naturalWidth);
  ok.addEventListener('load', function () { log.push('ok-load:' + ok.complete + ',' + ok.naturalWidth); });
  bad.addEventListener('error', function () { log.push('bad-error:' + bad.complete + ',' + bad.naturalWidth); });
  ok.decode().then(function () { log.push('ok-decoded'); });
  bad.decode().catch(function (e) { log.push('bad-decode:' + e.name); });
  var pre = new Image();
  pre.onload = function () { log.push('pre-load:' + pre.naturalWidth + 'x' + pre.naturalHeight + ',' + pre.isConnected); };
  pre.src = '/b.png';
  var none = new Image();
  log.push('none:' + none.complete);
</script></body>"#;

#[test]
fn images_report_load_error_and_preloads() {
    let origin = serve(vec![("/", "text/html", PAGE.as_bytes().to_vec()), ("/a.png", "image/png", png(7, 3)), ("/b.png", "image/png", png(4, 9))]);
    let mut engine = NirvanaEngine::new(400, 300);
    engine.set_background_image_loading(true);
    let url = format!("{origin}/");
    let nav = fetch_navigation_offline_safe(&url, &engine.create_nav_snapshot(&url)).expect("fetch page");
    engine.apply_prepared_navigation(nav);
    let want = ["ok-load:true,7", "bad-error:true,0", "ok-decoded", "bad-decode:EncodingError", "pre-load:4x9,false"];
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut log = String::new();
    while Instant::now() < deadline {
        engine.step_timers(16);
        engine.render();
        log = engine.evaluate_js("log.join(' ')").unwrap_or_default();
        if want.iter().all(|w| log.contains(w)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    for w in want {
        assert!(log.contains(w), "missing {w} in {log}");
    }
    assert!(log.contains("start:false,0"), "before loading: {log}");
    assert!(log.contains("none:true"), "an image with no source is complete: {log}");
}

/// One thread per request, and the missing image answers 300 ms late, so its failure
/// reaches the engine in a tick of its own, after the other images have loaded.
fn serve_slow_404(pages: Vec<(&'static str, &'static str, Vec<u8>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    let pages = std::sync::Arc::new(pages);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let pages = pages.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let found = pages.iter().find(|(p, _, _)| *p == path).map(|(_, c, b)| (*c, b.clone()));
                let (status, ctype, body) = match found {
                    Some((c, b)) => ("200 OK", c, b),
                    None => {
                        std::thread::sleep(Duration::from_millis(300));
                        ("404 Not Found", "text/plain", b"missing".to_vec())
                    }
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            });
        }
    });
    format!("http://{addr}")
}

/// A missing image whose 404 comes in after every other image has loaded still gets its
/// `error` event. Before, it only did when it arrived in the same tick as a loaded image;
/// this made `images_report_load_error_and_preloads` fail now and then on CI.
#[test]
fn a_late_404_alone_still_fires_error() {
    let origin = serve_slow_404(vec![
        ("/", "text/html", PAGE.as_bytes().to_vec()),
        ("/a.png", "image/png", png(7, 3)),
        ("/b.png", "image/png", png(4, 9)),
    ]);
    let mut engine = NirvanaEngine::new(400, 300);
    engine.set_background_image_loading(true);
    let url = format!("{origin}/");
    let nav = fetch_navigation_offline_safe(&url, &engine.create_nav_snapshot(&url)).expect("fetch page");
    engine.apply_prepared_navigation(nav);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut log = String::new();
    while Instant::now() < deadline {
        engine.step_timers(16);
        log = engine.evaluate_js("log.join(' ')").unwrap_or_default();
        if log.contains("bad-error") && log.contains("bad-decode") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(log.contains("ok-load:true,7"), "{log}");
    assert!(log.contains("bad-error:true,0"), "missing the error event: {log}");
    assert!(log.contains("bad-decode:EncodingError"), "decode() did not reject: {log}");
}
